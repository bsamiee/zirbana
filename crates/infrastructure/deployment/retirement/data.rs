use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::containers::is_running;
use zirbana_docker::{Docker, Project};
use zirbana_postgres::pgbouncer;
use zirbana_provisioning::execution::Outputs;

use super::discovery::Inputs;
use super::observation::Runtime;
use super::{RemovalError, in_use};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::ownership::unit;
use crate::record::{Instance, InstanceRecord};
use crate::services::ServiceTarget;
use crate::state::{Snapshot, VOLUME};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Server<'state> {
    pub(super) address: Address,
    name: &'state Name,
    machine: Option<&'state Name>,
    stored: &'state Instance,
    is_leaving: bool,
}

#[derive(Default)]
pub(super) struct Cleared {
    pub(super) settled: Vec<(Address, Result<Outputs, DeploymentError>)>,
    pub(super) unnamed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let is_emptied = |name: &Name| state.services.instances.get(name).is_some_and(|held| !held.is_shared());
    state.services.home(address).is_some() || volume_of(state, address).is_some_and(is_emptied)
}

fn volume_of<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Name> { state.volumes.keys().find(|name| state.services.address(name).child(Segment::Runtime) == *address) }

impl Inputs<'_> {
    pub(super) fn server<'state>(&self, state: &'state Snapshot, owner: &Address) -> Option<Server<'state>> {
        let name = state.services.home(owner).map_or_else(|| volume_of(state, owner), |(name, _)| Some(name))?;
        let (address, machine) = (state.services.address(name), state.volumes.get(name));
        let is_leaving = machine.is_some() && !self.declares(&address) && state.protection(&address).is_none();
        Some(Server { address, name, machine, stored: state.services.instances.get(name)?, is_leaving })
    }
}

// --- [REMOVAL]

impl Server<'_> {
    pub(super) fn whole(&self) -> Address { self.address.child(Segment::Runtime) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> { self.stored.ownership.iter().flat_map(|held| &held.shares).map(|(name, owner)| (owner, name.as_str())) }

    fn docker<'runtime>(&self, machines: &'runtime BTreeMap<Name, Runtime>) -> Result<Option<&'runtime Docker>, RemovalError> {
        self.machine.map(|name| machines.get(name).map(|runtime| &runtime.docker).ok_or_else(|| RemovalError::refused(format!("machine:{name} holds it and was not reached")))).transpose()
    }

    pub(super) async fn describe(&self, owner: &Address, data: &BTreeSet<String>, project: &Project, machines: &BTreeMap<Name, Runtime>) -> Result<Option<String>, DeploymentError> {
        let (volume, is_last) = (project.container_name(self.name), self.shares().all(|(share, _)| data.contains(&share.to_string())));
        let is_missing = match self.docker(machines)?.filter(|_| self.is_leaving) {
            Some(docker) => docker.volume(&volume).await?.is_none(),
            None => false,
        };
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| format!("{name} of {}", self.address));
        Ok((!is_missing).then(|| match held {
            Some(held) if self.is_leaving && is_last => format!("{held}, and volume {volume} once nothing else is on it"),
            Some(held) => held,
            None => format!("volume {volume} with everything on it"),
        }))
    }

    pub(super) async fn clear(
        &self,
        named: &BTreeSet<&Address>,
        state: &Snapshot,
        (project, accounts): (&Project, &Accounts),
        machines: &BTreeMap<Name, Runtime>,
        (is_blocked, bound): (bool, NonZero<usize>),
    ) -> Result<Cleared, DeploymentError> {
        let Some(docker) = self.docker(machines)? else {
            return Ok(Cleared { settled: self.each(named, bound, async |share| crate::hosted::dispose(&self.address, share, accounts, state, bound).await).await, ..Cleared::default() });
        };
        let target = ServiceTarget { docker, project, stored: InstanceRecord { name: self.name, instance: self.stored }, bound };
        if !self.is_leaving {
            return Ok(Cleared { settled: self.each(named, bound, async |share| target.dispose(share).await).await, ..Cleared::default() });
        }
        let gone = Outputs::default().with(VOLUME, self.name)?;
        let gone = || Cleared { settled: named.iter().map(|&owner| (owner.clone(), Ok(gone.clone()))).collect(), ..Cleared::default() };
        let name = target.container();
        let (server, volume) = tokio::join!(docker.container(&name), docker.volume(&name));
        let (server, volume) = (server?, volume?);
        (!(is_blocked && server.as_ref().is_some_and(is_running))).ok_or_else(in_use)?;
        let Some(volume) = volume else { return Ok(gone()) };
        self.stored.volume_conflict(&name, Some(&volume)).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        docker.stop_and_remove(&unit(project, self.name, Some(pgbouncer::NAME))?).await?;
        let is_last = self.shares().all(|(share, _)| named.contains(share));
        let cleared = if is_last && named.contains(&self.whole()) {
            None
        } else {
            let clearing = target.reached(server, async |reached| {
                let unnamed = if is_last { reached.unrecorded().await? } else { BTreeSet::new() };
                Ok(if is_last && unnamed.is_empty() { None } else { Some(Cleared { settled: self.each(named, bound, async |share| reached.dispose(share).await).await, unnamed }) })
            });
            Box::pin(clearing).await?
        };
        match cleared {
            Some(cleared) => Ok(cleared),
            None => {
                docker.remove(&name).await?;
                docker.remove_volume(&name).await?;
                Ok(gone())
            }
        }
    }

    async fn each(&self, named: &BTreeSet<&Address>, bound: NonZero<usize>, dispose: impl AsyncFn(&str) -> Result<(), DeploymentError>) -> Vec<(Address, Result<Outputs, DeploymentError>)> {
        let shares = self.shares().filter(|(owner, _)| named.contains(owner));
        stream::iter(shares).map(async |(owner, share)| (owner.clone(), dispose(share).await.map(|()| Outputs::default()))).buffer_unordered(bound.get()).collect().await
    }
}
