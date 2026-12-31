use std::collections::{BTreeMap, BTreeSet};

use bollard::models::Volume;
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, RecordedName, Segment};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::report::{Effect, Forgotten, Reason, Settlement};
use super::selection::Survey;
use super::workloads::Runtime;
use super::{Removing, in_use, refusal};
use crate::DeploymentError;
use crate::services::{Administration, ServiceTarget, postgres, removal::alike};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let holds =
        |(name, held): (&RecordedName, &Instance)| !held.is_shared() && held.address(name).child(Segment::Runtime) == *address && state.service_volumes(name).any(|volume| volume.machine().is_some());
    match address.segments() {
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] => true,
        [Segment::SharedFilesystem(_)] => state.work_of::<HostedFilesystem>(address).is_some(),
        [Segment::Instance(_), Segment::Runtime] if state.hosted_server(address).is_some() => true,
        _ => state.services.stored_in(address).is_some() || state.services.instances.iter().any(holds) || state.volumes.selected(address).next().is_some(),
    }
}

fn server_of<'state>(state: &'state Snapshot, owner: &Address) -> Option<(&'state Name, Option<&'state Name>)> {
    let copy = state.service_copies().find(|(copy, ..)| copy == owner).map(|(_, name, on)| (name, Some(on)));
    let whole = || state.services.stored_in(owner).or_else(|| state.stored().map(|(name, _)| name).find(|name| state.services.address(name).contains(owner)));
    copy.or_else(|| Some((whole()?, None)))
}

pub(super) fn data_on<'state>(state: &'state Snapshot, volumes: impl IntoIterator<Item = VolumeEntry<'state>>) -> BTreeSet<Address> {
    let owners = volumes.into_iter().map(VolumeEntry::owner);
    owners.flat_map(|owner| state.services.server(&owner).map_or_else(|| BTreeSet::from([owner.clone()]), |(server, instance)| instance.data(server))).collect()
}

impl<'run> Survey<'run> {
    pub(super) fn is_abandoned(&self, owner: &Address) -> bool {
        let (state, has_left) = (self.state, |on: Option<&Name>| on.is_some_and(|on| self.has_left(on)));
        match (state.volumes.at(owner), server_of(state, owner)) {
            (Some(volume), _) => has_left(volume.local_machine()),
            (None, Some((_, copy @ Some(_)))) => has_left(copy),
            (None, Some((name, None))) => state.loses_data(name, |volume| has_left(volume.local_machine())),
            (None, None) => false,
        }
    }

    pub(super) fn server(&self, owner: &Address) -> Option<Server<'run>> {
        let state = self.state;
        let (name, copy) = server_of(state, owner)?;
        let address = state.services.address(name);
        let writer = state.writing_machine(name).map(Id::name);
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

    fn left_behind(&self, owner: &Address) -> Option<Reason> {
        let survey = &self.survey;
        let is_whole = self.is_leaving && self.copy.is_none() && (*owner == self.whole() || self.shares().all(|(share, _)| survey.is_chosen(share)));
        let others = survey.state.service_copies().filter(|(copy, name, on)| is_whole && *name == self.name && Some(*on) != self.machine() && !survey.has_left(on) && !survey.is_chosen(copy));
        let others = others.map(|(copy, ..)| format!("`{copy}`")).collect::<Vec<_>>();
        (!others.is_empty()).then(|| Reason::Unnamed(format!("a copy of its data would stay on another machine. Name {} with `--delete` too", others.iter().format(" and "))))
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

    fn storage(&self, name: &str, machine: &Name) -> Result<VolumeEntry<'_>, DeploymentError> {
        let is_held = |volume: &VolumeEntry<'_>| volume.name() == name && volume.machine().is_none_or(|on| on == machine);
        self.survey.state.service_volumes(self.name).find(is_held).ok_or_else(|| refusal(format!("no retained storage matches {name}")))
    }

    pub(super) async fn describe(&self, owner: &Address, machines: &BTreeMap<Name, Runtime>) -> Result<Effect, DeploymentError> {
        let (survey, named) = (&self.survey, self.volume());
        let volume = named.map_or_else(|| survey.operator.project.container_name(self.name), str::to_owned);
        self.left_behind(owner).map_or(Ok(()), Err)?;
        match self.site {
            Site::Abandoned(machine) => return Ok(Effect::Forgotten(Forgotten::Machine(StepKind::Machine(machine).into()))),
            Site::Machine(machine) => {
                (!self.is_needed()).ok_or_else(|| refusal(format!("it follows the writer of {}. Lower `count` of its `standbys` and apply first", self.address)))?;
                let unread = || {
                    let next = format!("Run `destroy` once it answers, or forget both with `--delete {owner} --delete machine:{machine}`");
                    let left = Reason::Unnamed(format!("machine:{machine} left the definition and was not read. {next}"));
                    if survey.empties(machine) { left.into() } else { refusal(format!("machine:{machine} holds it and was not reached")) }
                };
                let runtime = machines.get(machine).ok_or_else(unread)?;
                match named {
                    None if self.is_leaving && runtime.view.lacks_volume(&volume) => return Ok(Effect::Object(None)),
                    Some(name) if survey.is_chosen(owner) => {
                        let stored = survey.observe_volume(self.storage(name, machine)?, &runtime.docker, machine).await?;
                        (self.is_leaving || stored.is_some()).ok_or_else(|| refusal(format!("the volume {name} is missing")))?;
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

impl Removing<'_> {
    pub(super) async fn clear(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (address, claim) = (&step.change.address, self.claimed.claim);
        let clearing = claim.beside(claim.state().writers.contains_key(address).then(|| address.operation()), async |_| {
            let state = claim.with_current_writers().await?;
            let survey = self.survey(&state);
            let named = self.plan.removals.iter().filter_map(|removal| removal.target.resource());
            let held = named.filter_map(|owner| Some((survey.server(owner).filter(|server| server.address == *address)?.copy, [owner])));
            for named in grouped::<_, _, BTreeSet<_>>(held).into_values().rev() {
                let Some(server) = named.first().and_then(|owner| survey.server(owner)) else { continue };
                self.clear_server(step, &server, &named).await?;
            }
            Ok(())
        });
        clearing.await
    }

    async fn clear_server(&self, step: &Step<'_, Infrastructure, DeploymentError>, server: &Server<'_>, named: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let (survey, state) = (&server.survey, server.survey.state);
        let writer = state.writing_machine(server.name).map(Id::name);
        server.copy.is_none_or(|on| writer.is_some_and(|writer| writer != on)).ok_or_else(|| refusal("it writes since the plan was made. Review the removal again"))?;
        match server.site {
            Site::Hosted => {
                let discard = async |shares| {
                    let discarding = async |hosted: Administration<'_>| postgres::discard(&hosted, state.services.stored(server.name)?.instance, &shares).await;
                    alike(&shares, Box::pin(survey.operator.administer(state.into(), server.name, discarding)).await)
                };
                discard_shares(step, server, named, discard).await;
            }
            Site::Abandoned(_) => {
                let (whole, is_protected) = (server.whole(), server.copy.is_none() && survey.protection(&server.address).is_some());
                let is_whole = !is_protected && server.shares().all(|(share, _)| named.contains(share));
                let outputs = if is_whole { server.gone() } else { Outputs::default() };
                named.iter().filter(|owner| is_whole || ***owner != whole).for_each(|owner| step.settle_part(owner, Ok(outputs.clone())));
            }
            Site::Machine(on) => {
                let target = ServiceTarget { docker: self.runtime(on)?.current().await?, stored: state.services.member(server.name, Some(on))? };
                let name = target.volume();
                match survey.observe_volume(server.storage(&name, on)?, target.docker, on).await?.as_ref() {
                    volume if server.is_leaving => Box::pin(self.end_server(step, server, named, target, volume)).await?,
                    Some(_) => {
                        discard_shares(step, server, named, async |shares| target.discard(shares).await).await;
                    }
                    None => return Err(refusal(format!("the volume {name} is missing"))),
                }
            }
        }
        Ok(())
    }

    async fn end_server(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        server: &Server<'_>,
        named: &BTreeSet<&Address>,
        target: ServiceTarget<'_>,
        volume: Option<&Volume>,
    ) -> Result<(), DeploymentError> {
        let occupants = target.occupants().await?;
        (!(self.is_blocked && occupants.is_running())).ok_or_else(in_use)?;
        let (whole, is_last, is_kept) = (server.whole(), server.shares().all(|(share, _)| named.contains(share)), server.volume().is_some());
        let clearing = async |reached: ServiceTarget<'_>| {
            let unnamed = if is_last { reached.unrecorded().await? } else { BTreeSet::new() };
            if is_last && !is_kept && unnamed.is_empty() {
                return Ok(Some((volume, server.gone())));
            }
            let is_cleared = discard_shares(step, server, named, async |shares| reached.discard(shares).await).await;
            if !unnamed.is_empty() {
                let reason = format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", "));
                self.settled.lock().insert(whole.clone().into(), Settlement::Kept(Reason::Stated(reason)));
            }
            Ok::<_, DeploymentError>((is_kept && is_last && is_cleared && unnamed.is_empty()).then(|| (None, Outputs::default())))
        };
        let ending = match volume {
            Some(_) if is_kept || !(is_last && named.contains(&whole)) => Box::pin(target.reached(&occupants, clearing)).await?,
            Some(_) | None => Some((volume, server.gone())),
        };
        if let Some((erased, outputs)) = ending {
            target.erase(&occupants, erased).await?;
            named.iter().for_each(|owner| step.settle_part(owner, Ok(outputs.clone())));
        }
        Ok(())
    }
}

async fn discard_shares<'held>(
    step: &Step<'_, Infrastructure, DeploymentError>,
    server: &'held Server<'_>,
    named: &BTreeSet<&Address>,
    discard: impl AsyncFnOnce(BTreeSet<&'held str>) -> BTreeMap<&'held str, Result<(), DeploymentError>>,
) -> bool {
    let owners = server.shares().filter(|(owner, _)| named.contains(owner)).map(|(owner, share)| (share, owner)).collect::<BTreeMap<_, _>>();
    let discarded = discard(owners.keys().copied().collect()).await;
    let is_cleared = discarded.values().all(Result::is_ok);
    discarded.into_iter().filter_map(|(share, outcome)| owners.get(share).zip(Some(outcome))).for_each(|(owner, outcome)| step.settle_part(owner, outcome.map(|()| Outputs::default())));
    is_cleared
}
