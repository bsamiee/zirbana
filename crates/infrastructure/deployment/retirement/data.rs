use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_provisioning::execution::Outputs;

use super::discovery::Inputs;
use super::observation::Runtime;
use super::report::Effect;
use super::{RemovalError, in_use};
use crate::record::{Instance, InstanceRecord};
use crate::services::ServiceTarget;
use crate::state::{Snapshot, VOLUME};
use crate::{DeploymentError, changes};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Server<'held> {
    pub(super) address: Address,
    name: &'held Name,
    machine: Option<&'held Name>,
    is_abandoned: bool,
    stored: &'held Instance,
    is_leaving: bool,
    inputs: &'held Inputs<'held>,
    state: &'held Snapshot,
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
    match address.segments() {
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] => true,
        [Segment::Instance(_), Segment::Runtime] if !matches!(crate::hosted::configuration(state, address), Ok(None)) => true,
        _ => state.services.stored_in(address).is_some() || volume_of(state, address).is_some_and(is_emptied),
    }
}

fn server_of<'state>(state: &'state Snapshot, owner: &Address) -> Option<&'state Name> { state.services.stored_in(owner).or_else(|| volume_of(state, owner)) }

fn volume_of<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Name> { state.stored().map(|(name, _)| name).find(|name| state.services.address(name).child(Segment::Runtime) == *address) }

impl Inputs<'_> {
    pub(super) fn is_abandoned(&self, state: &Snapshot, owner: &Address) -> bool {
        let server = state.services.stored_in(owner).or_else(|| state.stored().map(|(name, _)| name).find(|name| state.services.address(name).contains(owner)));
        server.and_then(|name| state.home(name)).is_some_and(|on| self.has_left(on))
    }

    pub(super) fn server<'held>(&'held self, state: &'held Snapshot, owner: &Address) -> Option<Server<'held>> {
        let name = server_of(state, owner)?;
        let (address, machine) = (state.services.address(name), state.home(name));
        let is_leaving = machine.is_some() && !self.declares(&address) && self.protection(state, &address).is_none();
        let is_abandoned = machine.is_some_and(|on| self.has_left(on));
        Some(Server { address, name, machine, is_abandoned, stored: state.services.instances.get(name)?, is_leaving, inputs: self, state })
    }
}

// --- [REMOVAL]

impl Server<'_> {
    pub(super) fn whole(&self) -> Address { self.address.child(Segment::Runtime) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> { self.stored.ownership.iter().flat_map(|held| &held.shares).map(|(name, owner)| (owner, name.as_str())) }

    fn runtime<'runtime>(&self, machines: &'runtime BTreeMap<Name, Runtime>) -> Result<Option<&'runtime Runtime>, RemovalError> {
        self.machine
            .map(|name| {
                machines.get(name).ok_or_else(|| RemovalError::refused(format!("machine:{name} holds it and was not reached. Run `destroy` once it is back, or drop it from `machines` if it is gone")))
            })
            .transpose()
    }

    pub(super) fn unread(&self, machines: &BTreeMap<Name, Runtime>) -> Option<&Name> { self.machine.filter(|name| self.inputs.former.contains(*name) && !machines.contains_key(*name)) }

    pub(super) fn describe(&self, owner: &Address, data: &BTreeSet<String>, machines: &BTreeMap<Name, Runtime>) -> Result<Effect, RemovalError> {
        if let Some(machine) = self.machine.filter(|_| self.is_abandoned) {
            return Ok(Effect::Abandoned(changes::machine(machine, None)));
        }
        let (volume, is_last) = (self.inputs.operator.project.container_name(self.name), self.shares().all(|(share, _)| data.contains(&share.to_string())));
        let leaving = self.runtime(machines)?.filter(|_| self.is_leaving);
        let is_missing = leaving.is_some_and(|runtime| runtime.view.lacks_volume(&volume));
        let is_bucket = matches!(owner.segments(), [.., Segment::Bucket(_)]);
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| format!("{name} of {}{}", self.address, if is_bucket { " with every object, locked ones too" } else { "" }));
        Ok(Effect::Object((!is_missing).then(|| match held {
            Some(held) if self.is_leaving && is_last => format!("{held}, and volume {volume} once nothing else is on it"),
            Some(held) => held,
            None => format!("volume {volume} with everything on it"),
        })))
    }

    pub(super) async fn clear(&self, named: &BTreeSet<&Address>, machines: &BTreeMap<Name, Runtime>, is_blocked: bool, bound: NonZero<usize>) -> Result<Cleared, DeploymentError> {
        if self.is_abandoned {
            return self.given_up(named);
        }
        let project = &self.inputs.operator.project;
        let target = self.runtime(machines)?.map(|Runtime { docker, .. }| ServiceTarget { docker, project, stored: InstanceRecord { name: self.name, instance: self.stored }, bound });
        match target {
            None => Ok(self.disposed(named, bound, async |share| crate::hosted::dispose(&self.address, share, &self.inputs.accounts, self.state, bound).await).await),
            Some(target) if self.is_leaving => Box::pin(self.leave(target, named, is_blocked)).await,
            Some(target) => Ok(self.disposed(named, bound, async |share| target.dispose(share).await).await),
        }
    }

    fn given_up(&self, named: &BTreeSet<&Address>) -> Result<Cleared, DeploymentError> {
        let (whole, is_protected) = (self.whole(), self.inputs.protection(self.state, &self.address).is_some());
        let is_whole = !is_protected && self.shares().all(|(share, _)| named.contains(share));
        let outputs = if is_whole { Outputs::default().with(VOLUME, self.name)? } else { Outputs::default() };
        let settled = named.iter().filter(|owner| is_whole || ***owner != whole).map(|&owner| (owner.clone(), Ok(outputs.clone())));
        Ok(Cleared { settled: settled.collect(), ..Cleared::default() })
    }

    async fn leave(&self, target: ServiceTarget<'_>, named: &BTreeSet<&Address>, is_blocked: bool) -> Result<Cleared, DeploymentError> {
        let name = target.container();
        let (occupants, volume) = tokio::join!(target.occupants(), target.docker.volume(&name));
        let (occupants, volume) = (occupants?, volume?);
        (!(is_blocked && occupants.is_running())).ok_or_else(in_use)?;
        let kept = self.state.volumes.0.iter().filter(|(point, held)| point.owner == self.address && held.volume == name);
        let remade = kept.filter_map(|(_, held)| held.loss(Some(volume.as_ref()?)).map(|_| format!("retained volume {name} is another one than the recorded, made at {}", held.created?))).next();
        remade.map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        let is_last = self.shares().all(|(share, _)| named.contains(share));
        let kept = match volume.filter(|_| !(is_last && named.contains(&self.whole()))) {
            None => None,
            Some(_) => {
                let clearing = target.reached(&occupants, async |reached| {
                    let unnamed = OptionFuture::from(is_last.then(|| reached.unrecorded())).await.transpose()?;
                    Ok(match unnamed {
                        Some(unnamed) if unnamed.is_empty() => None,
                        unnamed => Some(Cleared { unnamed: unnamed.unwrap_or_default(), ..self.disposed(named, target.bound, async |share| reached.dispose(share).await).await }),
                    })
                });
                Box::pin(clearing).await?
            }
        };
        match kept {
            Some(cleared) => Ok(cleared),
            None => {
                target.erase(&occupants).await?;
                let gone = Outputs::default().with(VOLUME, self.name)?;
                Ok(Cleared { settled: named.iter().map(|&owner| (owner.clone(), Ok(gone.clone()))).collect(), ..Cleared::default() })
            }
        }
    }

    async fn disposed(&self, named: &BTreeSet<&Address>, bound: NonZero<usize>, dispose: impl AsyncFn(&str) -> Result<(), DeploymentError>) -> Cleared {
        let shares = self.shares().filter(|(owner, _)| named.contains(owner));
        let settled = stream::iter(shares).map(async |(owner, share)| (owner.clone(), dispose(share).await.map(|()| Outputs::default()))).buffer_unordered(bound.get()).collect().await;
        Cleared { settled, ..Cleared::default() }
    }
}
