use std::collections::{BTreeMap, BTreeSet};

use bollard::models::Volume;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::report::{Effect, Forgotten, Reason, Settlement};
use super::selection::Survey;
use super::workloads::Runtime;
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::services::{ServiceTarget, removal::alike};
use crate::state::Snapshot;
use crate::state::record::Instance;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::filesystems::HostedFilesystem;
use crate::state::work::servers::Disposal;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Server<'held> {
    pub(super) address: Address,
    name: &'held Name,
    site: Site<'held>,
    copy: Option<&'held Name>,
    stored: &'held Instance,
    is_leaving: bool,
    survey: Survey<'held>,
}

#[derive(Clone, Copy)]
enum Site<'held> {
    Hosted,
    Abandoned(&'held Name),
    Machine(&'held Name),
}

#[derive(Default)]
struct Cleared {
    settled: Vec<(Address, Result<Outputs<Infrastructure>, DeploymentError>)>,
    unnamed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let is_emptied = |name: &Name| state.services.instances.get(name).is_some_and(|held| !held.is_shared());
    match address.segments() {
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] => true,
        [Segment::SharedFilesystem(_)] => state.work_of::<HostedFilesystem>(address).is_some(),
        [Segment::Instance(_), Segment::Runtime] if state.hosted_server(address).is_some() => true,
        _ => state.services.stored_in(address).is_some() || volume_of(state, address).is_some_and(is_emptied) || state.volumes.selected(address).next().is_some(),
    }
}

fn server_of<'state>(state: &'state Snapshot, owner: &Address) -> Option<&'state Name> { state.services.stored_in(owner).or_else(|| volume_of(state, owner)) }

fn volume_of<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Name> {
    state.stored().map(|(name, _)| name).find(|name| state.services.address(name).child(Segment::Runtime) == *address)
}

impl<'run> Survey<'run> {
    pub(super) fn is_abandoned(&self, owner: &Address) -> bool {
        let state = self.state;
        if let Some((.., on)) = state.service_copies().find(|(copy, ..)| copy == owner) {
            return self.has_left(on);
        }
        match owner.kind() {
            Kind::Volume => state.volumes.named_at(owner).and_then(|volume| VolumeEntry::from(volume).local_machine()).is_some_and(|on| self.has_left(on)),
            _ => {
                let server = state.services.stored_in(owner).or_else(|| state.stored().map(|(name, _)| name).find(|name| state.services.address(name).contains(owner)));
                server.is_some_and(|name| state.loses_data(name, |volume| volume.local_machine().is_some_and(|on| self.has_left(on))))
            }
        }
    }

    pub(super) fn server(&self, owner: &Address) -> Option<Server<'run>> {
        let state = self.state;
        let (name, copy) = state.service_copies().find(|(copy, ..)| copy == owner).map(|(_, name, on)| (name, Some(on))).or_else(|| Some((server_of(state, owner)?, None)))?;
        let address = state.services.address(name);
        let writer = state.writer(name).ok().and_then(|server| server.machine).map(Id::name);
        let volume = state
            .service_volumes(name)
            .filter(|volume| copy.is_none() || volume.machine() == copy)
            .min_by_key(|volume| (volume.machine().is_some_and(|on| self.has_left(on)), volume.machine() != writer));
        let site = match (volume.and_then(VolumeEntry::local_machine), volume.and_then(VolumeEntry::machine)) {
            (Some(on), _) if self.has_left(on) => Site::Abandoned(on),
            (_, Some(on)) => Site::Machine(on),
            (_, None) => Site::Hosted,
        };
        let is_leaving = matches!(site, Site::Machine(_)) && (copy.is_some() || !self.declares(&address) && self.protection(&address).is_none());
        Some(Server { address, name, site, copy, stored: state.services.instances.get(name)?, is_leaving, survey: *self })
    }
}

// --- [REVIEW]

impl Server<'_> {
    fn whole(&self) -> Address { self.address.child(self.copy.map_or(Segment::Runtime, |on| Segment::Machine(on.clone()))) }

    const fn machine(&self) -> Option<&Name> {
        match self.site {
            Site::Machine(on) | Site::Abandoned(on) => Some(on),
            Site::Hosted => None,
        }
    }

    fn volume(&self) -> Option<&str> { Some(self.survey.state.services.member(self.name, self.machine()).ok()?.member.volume.as_ref()?.volume.as_str()) }

    pub(super) fn left_behind(&self, owner: &Address) -> BTreeSet<Address> {
        let survey = &self.survey;
        let is_whole = self.is_leaving && self.copy.is_none() && (*owner == self.whole() || self.shares().all(|(share, _)| survey.is_chosen(share)));
        let others = survey.state.service_copies().filter(|(copy, name, on)| is_whole && *name == self.name && Some(*on) != self.machine() && !survey.has_left(on) && !survey.is_chosen(copy));
        others.map(|(copy, ..)| copy).collect()
    }

    fn is_needed(&self) -> bool {
        let follows = |on: &Name| self.survey.state.services.has_data(self.name, on);
        let mut shares = self.stored.ownership.iter().flat_map(|held| held.shares.values()).peekable();
        let is_ending = self.survey.is_chosen(&self.address.child(Segment::Runtime)) || shares.peek().is_some() && shares.all(|share| self.survey.is_chosen(share));
        !is_ending && self.copy.is_some_and(follows)
    }

    fn gone(&self) -> Outputs<Infrastructure> { self.copy.map_or_else(|| Outputs::of::<Disposal>(self.name.clone().into()), |_| Outputs::default()) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> {
        self.stored.ownership.iter().filter(|_| self.copy.is_none()).flat_map(|held| &held.shares).map(|(name, owner)| (owner, name.as_str()))
    }

    pub(super) fn unread(&self, machines: &BTreeMap<Name, Runtime>) -> Option<&Name> {
        let Site::Machine(name) = self.site else { return None };
        (self.survey.empties(name) && !machines.contains_key(name)).then_some(name)
    }

    fn storage(&self, name: &str, machine: &Name) -> Result<VolumeEntry<'_>, RemovalError> {
        let is_held = |volume: &VolumeEntry<'_>| volume.name() == name && volume.machine().is_none_or(|on| on == machine);
        self.survey.state.service_volumes(self.name).find(is_held).ok_or_else(|| RemovalError::refused(format!("no retained storage matches {name}")))
    }

    pub(super) async fn describe(&self, owner: &Address, machines: &BTreeMap<Name, Runtime>) -> Result<Effect, DeploymentError> {
        let (survey, named) = (&self.survey, self.volume());
        let volume = named.map_or_else(|| survey.operator.project.container_name(self.name), str::to_owned);
        match self.site {
            Site::Abandoned(machine) => return Ok(Effect::Forgotten(Forgotten::Machine(StepKind::Machine(machine).into()))),
            Site::Machine(machine) => {
                (!self.is_needed()).ok_or_else(|| RemovalError::refused(format!("it follows the writer of {}. Lower `count` of its `standbys` and apply first", self.address)))?;
                let runtime = machines.get(machine).ok_or_else(|| RemovalError::refused(format!("machine:{machine} holds it and was not reached")))?;
                match named {
                    None if self.is_leaving && runtime.view.lacks_volume(&volume) => return Ok(Effect::Object(None)),
                    Some(name) if survey.is_chosen(owner) => {
                        let stored = survey.observe_volume(self.storage(name, machine)?, &runtime.docker, machine).await?;
                        (self.is_leaving || stored.is_some()).ok_or_else(|| RemovalError::refused(format!("the volume {name} is missing")))?;
                    }
                    _ => (),
                }
            }
            Site::Hosted => (),
        }
        let is_last = self.shares().all(|(share, _)| survey.is_chosen(share));
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| match owner.kind() {
            Kind::Bucket => format!("{name} of {} with every object, locked ones too", self.address),
            _ => format!("{name} of {}", self.address),
        });
        Ok(Effect::Object(Some(match (held, named, self.copy) {
            (Some(held), None, _) if self.is_leaving && is_last => format!("{held}, and volume {volume} once nothing else is on it"),
            (Some(held), ..) => held,
            (None, Some(_), _) => format!("the server of {volume}"),
            (None, None, Some(on)) => format!("volume {volume} on machine:{on}, a copy of {}", self.address),
            (None, None, None) => format!("volume {volume} with everything on it"),
        })))
    }
}

// --- [REMOVAL]

impl Server<'_> {
    async fn clear<'runtime>(&self, named: &BTreeSet<&Address>, machine: impl FnOnce(&Name) -> Result<&'runtime Runtime, RemovalError>, is_blocked: bool) -> Result<Cleared, DeploymentError> {
        let state = self.survey.state;
        let writer = state.writer(self.name).ok().and_then(|server| server.machine).map(Id::name);
        self.copy.is_none_or(|on| writer.is_some_and(|writer| writer != on)).ok_or_else(|| RemovalError::refused("it writes since the plan was made. Review the removal again"))?;
        match self.site {
            Site::Hosted => {
                let discard = async |shares| alike(&shares, Box::pin(self.survey.operator.discard_hosted_databases(&self.address, &shares, state)).await);
                Ok(self.discarded(named, discard).await)
            }
            Site::Abandoned(_) => Ok(self.given_up(named)),
            Site::Machine(on) => {
                let target = ServiceTarget { docker: machine(on)?.current().await?, stored: state.services.member(self.name, Some(on))? };
                let name = target.volume();
                match self.survey.observe_volume(self.storage(&name, on)?, target.docker, on).await?.as_ref() {
                    volume if self.is_leaving => Box::pin(self.leave(target, volume, named, is_blocked)).await,
                    Some(_) => Ok(self.discarded(named, async |shares| target.discard(shares).await).await),
                    None => Err(RemovalError::refused(format!("the volume {name} is missing")).into()),
                }
            }
        }
    }

    fn given_up(&self, named: &BTreeSet<&Address>) -> Cleared {
        let (whole, is_protected) = (self.whole(), self.copy.is_none() && self.survey.protection(&self.address).is_some());
        let is_whole = !is_protected && self.shares().all(|(share, _)| named.contains(share));
        let outputs = if is_whole { self.gone() } else { Outputs::default() };
        let settled = named.iter().filter(|owner| is_whole || ***owner != whole).map(|&owner| (owner.clone(), Ok(outputs.clone())));
        Cleared { settled: settled.collect(), ..Cleared::default() }
    }

    async fn leave(&self, target: ServiceTarget<'_>, volume: Option<&Volume>, named: &BTreeSet<&Address>, is_blocked: bool) -> Result<Cleared, DeploymentError> {
        let occupants = target.occupants().await?;
        (!(is_blocked && occupants.is_running())).ok_or_else(RemovalError::in_use)?;
        let is_last = self.shares().all(|(share, _)| named.contains(share));
        let is_named = self.volume().is_some();
        let kept = match volume.filter(|_| is_named || !(is_last && named.contains(&self.whole()))) {
            None => None,
            Some(_) => {
                let clearing = target.reached(&occupants, async |reached| {
                    let unnamed = OptionFuture::from(is_last.then(|| reached.unrecorded())).await.transpose()?;
                    Ok(match unnamed {
                        Some(unnamed) if unnamed.is_empty() && !is_named => None,
                        unnamed => Some(Cleared { unnamed: unnamed.unwrap_or_default(), ..self.discarded(named, async |shares| reached.discard(shares).await).await }),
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
                let gone = self.gone();
                Ok(Cleared { settled: named.iter().map(|&owner| (owner.clone(), Ok(gone.clone()))).collect(), ..Cleared::default() })
            }
        }
    }

    async fn discarded<'held>(&'held self, named: &BTreeSet<&Address>, discard: impl AsyncFnOnce(BTreeSet<&'held str>) -> BTreeMap<&'held str, Result<(), DeploymentError>>) -> Cleared {
        let owners = self.shares().filter(|(owner, _)| named.contains(owner)).map(|(owner, share)| (share, owner)).collect::<BTreeMap<_, _>>();
        let discarded = discard(owners.keys().copied().collect()).await;
        let settled = discarded.into_iter().filter_map(|(share, outcome)| Some(((*owners.get(share)?).clone(), outcome.map(|()| Outputs::default()))));
        Cleared { settled: settled.collect(), ..Cleared::default() }
    }
}

impl Removing<'_> {
    pub(super) async fn clear(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (address, claim) = (&step.change.address, self.claimed.claim);
        let guarded = claim.state().writers.keys().filter(|instance| *instance == address).cloned().collect::<BTreeSet<_>>();
        let clearing = claim.replicating(&guarded, async |_| {
            let state = claim.with_current_writers().await?;
            let survey = self.survey(&state);
            let named = self.plan.removals.resources.keys().filter(|owner| survey.server(owner).is_some_and(|server| server.address == *address)).collect::<BTreeSet<_>>();
            named.iter().all(|owner| self.found.resources.contains_key(*owner)).ok_or_else(|| self.plan.stale(Difference::Observed))?;
            let (copies, shares): (BTreeSet<_>, BTreeSet<_>) = named.into_iter().partition(|owner| state.service_copies().any(|(copy, ..)| copy == **owner));
            let groups = copies.into_iter().map(|copy| BTreeSet::from([copy])).chain((!shares.is_empty()).then_some(shares));
            stream::iter(groups).map(Ok).try_for_each(async |named| self.clear_named(step, survey, &named).await).await
        });
        clearing.await
    }

    async fn clear_named(&self, step: &Step<'_, Infrastructure, DeploymentError>, survey: Survey<'_>, named: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let Some(server) = named.first().and_then(|owner| survey.server(owner)) else { return Ok(()) };
        let Cleared { settled, unnamed } = server.clear(named, |on| self.runtime(on), self.is_blocked).await?;
        settled.into_iter().for_each(|(owner, result)| step.settle_part(&owner, result));
        if !unnamed.is_empty() {
            let whole = server.whole();
            let reason = Reason::Stated(format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", ")));
            self.settled.lock().insert(whole.into(), Settlement::Kept(reason));
        }
        Ok(())
    }
}
