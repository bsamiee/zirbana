use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::report::{Effect, Reason, Settlement, Target};
use super::selection::Inputs;
use super::volumes::Stored;
use super::workloads::Runtime;
use super::{RemovalError, Removing, in_use};
use crate::services::ServiceTarget;
use crate::state::record::{Instance, InstanceRecord};
use crate::state::{Snapshot, VOLUME};
use crate::{DeploymentError, changes::machine_address};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Server<'held> {
    pub(super) address: Address,
    name: &'held Name,
    site: Site<'held>,
    stored: &'held Instance,
    is_leaving: bool,
    inputs: &'held Inputs<'held>,
    state: &'held Snapshot,
}

#[derive(Clone, Copy)]
enum Site<'held> {
    Hosted,
    Abandoned(&'held Name),
    Machine(&'held Name),
}

#[derive(Default)]
struct Cleared {
    settled: Vec<(Address, Result<Outputs, DeploymentError>)>,
    unnamed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let is_emptied = |name: &Name| state.services.instances.get(name).is_some_and(|held| !held.is_shared());
    match address.segments() {
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] => true,
        [Segment::Instance(_), Segment::Runtime] if !matches!(crate::services::hosted::configuration(state, address), Ok(None)) => true,
        _ => state.services.stored_in(address).is_some() || volume_of(state, address).is_some_and(is_emptied) || state.volumes.selected(address).next().is_some(),
    }
}

fn server_of<'state>(state: &'state Snapshot, owner: &Address) -> Option<&'state Name> { state.services.stored_in(owner).or_else(|| volume_of(state, owner)) }

fn volume_of<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Name> {
    state.stored().map(|(name, _)| name).find(|name| state.services.address(name).child(Segment::Runtime) == *address)
}

impl Inputs<'_> {
    pub(super) fn is_abandoned(&self, state: &Snapshot, owner: &Address) -> bool {
        let volume = match owner.kind() {
            Kind::Volume => state.volumes.of(owner).next(),
            _ => {
                let server = state.services.stored_in(owner).or_else(|| state.stored().map(|(name, _)| name).find(|name| state.services.address(name).contains(owner)));
                server.and_then(|name| state.service_volume(name))
            }
        };
        volume.is_some_and(|(point, held)| held.disk().is_none() && point.replica.machine.as_ref().is_some_and(|on| self.has_left(on)))
    }

    pub(super) fn server<'held>(&'held self, state: &'held Snapshot, owner: &Address) -> Option<Server<'held>> {
        let name = server_of(state, owner)?;
        let address = state.services.address(name);
        let storage = state.service_volume(name).and_then(|(point, held)| Some((point.replica.machine.as_ref()?, held)));
        let site = match storage {
            None => Site::Hosted,
            Some((on, held)) if held.disk().is_none() && self.has_left(on) => Site::Abandoned(on),
            Some((on, _)) => Site::Machine(on),
        };
        let is_leaving = matches!(site, Site::Machine(_)) && !self.declares(&address) && self.protection(state, &address).is_none();
        Some(Server { address, name, site, stored: state.services.instances.get(name)?, is_leaving, inputs: self, state })
    }
}

// --- [REMOVAL]

impl Server<'_> {
    fn whole(&self) -> Address { self.address.child(Segment::Runtime) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> { self.stored.ownership.iter().flat_map(|held| &held.shares).map(|(name, owner)| (owner, name.as_str())) }

    pub(super) fn unread(&self, machines: &BTreeMap<Name, Runtime>) -> Option<&Name> {
        let Site::Machine(name) = self.site else { return None };
        (self.inputs.former.contains(name) && !machines.contains_key(name)).then_some(name)
    }

    fn storage(&self, name: &str) -> Result<Stored<'_>, RemovalError> {
        let recorded = self.state.service_volume(self.name).filter(|(_, held)| held.volume == name);
        recorded.map(|(point, held)| Stored { point, held }).ok_or_else(|| RemovalError::refused(format!("no retained storage matches {name}")))
    }

    pub(super) async fn describe(&self, owner: &Address, data: &BTreeSet<String>, machines: &BTreeMap<Name, Runtime>) -> Result<Effect, DeploymentError> {
        let named = self.stored.volume.as_ref();
        let (volume, is_last) = (named.cloned().unwrap_or_else(|| self.inputs.operator.project.container_name(self.name)), self.shares().all(|(share, _)| data.contains(&share.to_string())));
        match self.site {
            Site::Abandoned(machine) => return Ok(Effect::Abandoned(machine_address(machine, None))),
            Site::Machine(machine) => {
                let runtime = machines.get(machine).ok_or_else(|| RemovalError::refused(format!("machine:{machine} holds it and was not reached")))?;
                match named {
                    None if self.is_leaving && runtime.view.lacks_volume(&volume) => return Ok(Effect::Object(None)),
                    Some(name) if data.contains(&owner.to_string()) => {
                        let stored = self.storage(name)?.service(self.inputs, self.state, &runtime.docker).await?;
                        (self.is_leaving || stored.is_some()).ok_or_else(|| RemovalError::refused(format!("the volume {name} is missing")))?;
                    }
                    _ => (),
                }
            }
            Site::Hosted => (),
        }
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| match owner.kind() {
            Kind::Bucket => format!("{name} of {} with every object, locked ones too", self.address),
            _ => format!("{name} of {}", self.address),
        });
        Ok(Effect::Object(Some(match held {
            Some(held) if self.is_leaving && is_last && named.is_none() => format!("{held}, and volume {volume} once nothing else is on it"),
            Some(held) => held,
            None if named.is_some() => format!("the server of {volume}"),
            None => format!("volume {volume} with everything on it"),
        })))
    }

    async fn clear<'runtime>(
        &self,
        named: &BTreeSet<&Address>,
        machine: impl FnOnce(&Name) -> Result<&'runtime Runtime, RemovalError>,
        is_blocked: bool,
        bound: NonZero<usize>,
    ) -> Result<Cleared, DeploymentError> {
        let project = &self.inputs.operator.project;
        match self.site {
            Site::Hosted => {
                let dispose = async |share: &str| Box::pin(crate::services::hosted::dispose(&self.address, share, self.inputs.operator.supplier_accounts().await?, self.state, bound)).await;
                Ok(self.disposed(named, NonZero::<usize>::MIN, dispose).await)
            }
            Site::Abandoned(_) => self.given_up(named),
            Site::Machine(on) => {
                let docker = machine(on)?.current().await?;
                let target = ServiceTarget { docker, project, stored: InstanceRecord { name: self.name, instance: self.stored }, bound };
                let name = target.volume();
                let volume = self.storage(&name)?.service(self.inputs, self.state, target.docker).await?;
                match volume.as_ref() {
                    volume if self.is_leaving => Box::pin(self.leave(target, volume, named, is_blocked)).await,
                    Some(_) => Ok(self.disposed(named, bound, async |share| target.dispose(share).await).await),
                    None => Err(RemovalError::refused(format!("the volume {name} is missing")).into()),
                }
            }
        }
    }

    fn given_up(&self, named: &BTreeSet<&Address>) -> Result<Cleared, DeploymentError> {
        let (whole, is_protected) = (self.whole(), self.inputs.protection(self.state, &self.address).is_some());
        let is_whole = !is_protected && self.shares().all(|(share, _)| named.contains(share));
        let outputs = is_whole.then(|| Outputs::default().with(VOLUME, self.name)).transpose()?.unwrap_or_default();
        let settled = named.iter().filter(|owner| is_whole || ***owner != whole).map(|&owner| (owner.clone(), Ok(outputs.clone())));
        Ok(Cleared { settled: settled.collect(), ..Cleared::default() })
    }

    async fn leave(&self, target: ServiceTarget<'_>, volume: Option<&bollard::models::Volume>, named: &BTreeSet<&Address>, is_blocked: bool) -> Result<Cleared, DeploymentError> {
        let occupants = target.occupants().await?;
        (!(is_blocked && occupants.is_running())).ok_or_else(in_use)?;
        let is_last = self.shares().all(|(share, _)| named.contains(share));
        let is_named = self.stored.volume.is_some();
        let kept = match volume.filter(|_| is_named || !(is_last && named.contains(&self.whole()))) {
            None => None,
            Some(_) => {
                let clearing = target.reached(&occupants, async |reached| {
                    let unnamed = OptionFuture::from(is_last.then(|| reached.unrecorded())).await.transpose()?;
                    Ok(match unnamed {
                        Some(unnamed) if unnamed.is_empty() && !is_named => None,
                        unnamed => Some(Cleared { unnamed: unnamed.unwrap_or_default(), ..self.disposed(named, target.bound, async |share| reached.dispose(share).await).await }),
                    })
                });
                Box::pin(clearing).await?
            }
        };
        match kept {
            Some(mut cleared) if is_named && is_last && cleared.unnamed.is_empty() && cleared.settled.iter().all(|(_, result)| result.is_ok()) => {
                target.erase(&occupants, None).await?;
                cleared.settled.extend(named.get(&self.whole()).map(|&owner| (owner.clone(), Ok(Outputs::default()))));
                Ok(cleared)
            }
            Some(cleared) => Ok(cleared),
            None => {
                target.erase(&occupants, volume).await?;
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

impl Removing<'_> {
    pub(super) async fn clear(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, address) = (&self.suppliers.claim.state(), &step.change.address);
        let named = self.plan.actions.iter().filter_map(|(target, effect)| match target {
            Target::Resource(owner) if self.inputs.server(state, owner).is_some_and(|server| server.address == *address) => Some(self.confirmed(target, effect).map(|_| owner)),
            _ => None,
        });
        let named = named.collect::<Result<BTreeSet<_>, _>>()?;
        let Some(server) = named.first().and_then(|owner| self.inputs.server(state, owner)) else { return Ok(()) };
        let Cleared { settled, unnamed } = server.clear(&named, |on| self.runtime(&machine_address(on, None)), self.is_blocked, self.bound).await?;
        settled.into_iter().for_each(|(owner, result)| step.settle_part(&owner, result));
        if !unnamed.is_empty() {
            let whole = server.whole();
            let reason = Reason::Stated(format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", ")));
            self.settled.lock().insert(Target::Resource(whole), Settlement::Kept(reason));
        }
        Ok(())
    }
}
