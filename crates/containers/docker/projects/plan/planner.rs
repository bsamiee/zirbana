use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{HealthStatusEnum, Network, NetworkCreateRequest, Volume};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};

use super::{Change, Interruption, Policy, Removal, Run, Step};
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::specification::ContainerSpec;
use crate::containers::{Container, State, files::Edit, health::Check, succession::Occupancy};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::{self, Membership};
use crate::ownership::{Conflict, ConflictOwner, Label, Project, Resource, SharedNetwork};
use crate::projects::Observation;
use crate::projects::replacement::{Handover, Member, Record, Replacement, Stage};
use crate::volumes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Ownership<'plan> {
    project: &'plan Project,
    home: Option<&'plan str>,
    is_teardown: bool,
}

impl Ownership<'_> {
    pub(super) fn covers(self, labels: Option<&HashMap<String, String>>) -> bool {
        self.project.owns(labels) && self.project.namespace.value(labels, Label::Home).is_none_or(|owner| self.home.map_or(self.is_teardown, |home| owner == home))
    }

    fn manages(self, labels: Option<&HashMap<String, String>>) -> bool { self.covers(labels) && self.project.manages(labels) }
}

#[derive(Clone, Copy)]
struct Holder<'plan> {
    container: &'plan Container,
    is_revived: bool,
}

pub(super) struct Settlement<'plan> {
    replacement: &'plan Replacement,
    handover: Handover,
}

impl Settlement<'_> {
    fn resource(&self) -> Resource { Resource::Replacement(self.replacement.name().to_owned()) }
}

pub(super) struct Planner<'plan> {
    pub(super) observed: &'plan Observation,
    pub(super) policy: &'plan Policy,
    pub(super) ownership: Ownership<'plan>,
    pub(super) requests: BTreeMap<String, NetworkCreateRequest>,
    pub(super) networks: BTreeMap<&'plan str, &'plan Network>,
    pub(super) volumes: BTreeMap<&'plan str, &'plan Volume>,
    pub(super) containers: BTreeMap<&'plan str, &'plan Container>,
    sets: Vec<&'plan [ContainerSpec]>,
    replacements: Vec<Replacement>,
}

impl<'plan> Planner<'plan> {
    pub(super) fn new(sets: Vec<&'plan [ContainerSpec]>, observed: &'plan Observation, policy: &'plan Policy) -> Self {
        let project = &observed.project;
        let specs = || sets.iter().copied().flatten();
        let mut homes = iter::once(project).chain(specs().map(|spec| &spec.project)).filter_map(|owned| Some(owned.owner.as_ref()?.home.as_str()));
        let ownership = Ownership { project, home: policy.home.as_deref().or_else(|| homes.next()), is_teardown: specs().next().is_none() };
        let is_external = |network: &Network| project.external_network.is_some() && network.name == project.external_network || SharedNetwork::is_joined_by(project, network);
        let networks = observed.networks.iter().filter(|network| ownership.covers(network.labels.as_ref()) || is_external(network));
        let networks = networks.filter_map(|network| Some((network.name.as_deref()?, network))).collect();
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect();
        let containers = observed.containers.iter().filter(|container| ownership.manages(container.labels())).map(|container| (container.id.as_str(), container)).collect::<BTreeMap<_, _>>();
        let mut replacements = Replacement::read(project, containers.values().map(|&container| container.into()));
        replacements.retain(|replacement| specs().any(|spec| concerns(replacement, spec)));
        let requests = networks::requested(project, specs());
        Self { observed, policy, ownership, requests, networks, volumes, containers, sets, replacements }
    }

    pub(super) fn specs(&self) -> impl Iterator<Item = &'plan ContainerSpec> { self.sets.iter().copied().flatten() }

    // --- [NAMES]

    fn names<'state>(&self, settlements: &[Settlement<'state>]) -> BTreeMap<&'state str, Holder<'plan>>
    where 'plan: 'state {
        let settling = settlements.iter().flat_map(|settlement| settlement.replacement.records()).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        let unchanged = self.containers.values().filter(|container| !settling.contains(container.id.as_str())).map(|container| (container.name.as_str(), Holder { container, is_revived: false }));
        let staying = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.handover).0);
        let settled = staying.filter_map(|record| {
            let container = *self.containers.get(record.id.as_str())?;
            Some((record.name.as_str(), Holder { container, is_revived: record.role.order().is_some() }))
        });
        unchanged.chain(settled).collect()
    }

    // --- [SETTLEMENTS]

    pub(super) fn settlements(&self) -> Result<Vec<Settlement<'_>>, DockerError> {
        let (kept, mut settlements): (Vec<_>, Vec<_>) = self.replacements.iter().partition_map(|replacement| match (replacement.stage, replacement.stage.due()) {
            (_, None) => Either::Left(replacement),
            (Stage::Ready, Some(_)) if !self.is_sound(replacement) => Either::Right(Settlement { replacement, handover: Handover::RollBack }),
            (_, Some(handover)) => Either::Right(Settlement { replacement, handover }),
        });
        let names = self.names(&settlements);
        let superseded = kept.into_iter().map(|replacement| {
            let succeeding = self.is_superseded(replacement, &names)?.then(|| self.succeeding(replacement)).transpose()?;
            Ok::<_, DockerError>(succeeding.map(|handover| Settlement { replacement, handover }))
        });
        let superseded = superseded.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        settlements.extend(superseded);
        Ok(settlements)
    }

    fn is_sound(&self, replacement: &Replacement) -> bool {
        let is_sound = |container: &&Container| container.is_running() || container.is_completed() || container.state == State::Created;
        replacement.successors.iter().all(|record| self.containers.get(record.id.as_str()).is_some_and(is_sound))
    }

    fn is_superseded(&self, replacement: &Replacement, names: &BTreeMap<&str, Holder<'_>>) -> Result<bool, DockerError> {
        let concerned = self.sets.iter().filter(|set| set.iter().any(|spec| concerns(replacement, spec)));
        let steps = concerned.map(|set| self.set_steps(set, names, &[])).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        Ok(steps.iter().flat_map(|step| step.change.members()).any(|member| concerns(replacement, &member.spec)))
    }

    fn succeeding(&self, replacement: &Replacement) -> Result<Handover, DockerError> {
        let serves = |records: &[Record]| records.iter().any(|record| self.policy.serving.contains(&record.id));
        let is_kept = || self.specs().any(|spec| spec.keeps_predecessor && concerns(replacement, spec));
        match (serves(&replacement.successors), serves(&replacement.predecessors)) {
            (true, true) => Err(replacement.conflict(ConflictOwner::Serving)),
            (true, false) => Ok(Handover::Complete),
            (false, false) if !is_kept() && self.is_sound(replacement) => Ok(Handover::Complete),
            (false, _) => Ok(Handover::RollBack),
        }
    }

    pub(super) fn settling(&self, settlements: &[Settlement<'_>]) -> impl Iterator<Item = Step> {
        let is_active = |records: &[Record]| records.iter().any(|record| self.containers.get(record.id.as_str()).is_some_and(|container| container.is_active()));
        let named = settlements.iter().map(|&Settlement { replacement, handover }| {
            let (staying, leaving) = replacement.sides(handover);
            let interruption = match (is_active(leaving), is_active(staying)) {
                (false, _) => Interruption::None,
                (true, true) => Interruption::Connections,
                (true, false) => Interruption::Service,
            };
            (replacement.name().to_owned(), (replacement.id.clone(), handover, interruption))
        });
        named.into_group_map().into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).map(|(name, settled)| {
            let interruption = settled.iter().map(|&(_, _, interruption)| interruption).max().unwrap_or_default();
            let transactions = settled.into_iter().map(|(transaction, handover, _)| (transaction, handover)).collect();
            Step { change: Change::Settle { name, transactions, interruption }, .. }
        })
    }

    // --- [CONTAINERS]

    pub(super) fn steps(&self, settlements: &[Settlement<'_>]) -> Result<Vec<Step>, DockerError> {
        let names = self.names(settlements);
        self.sets.iter().map(|set| self.set_steps(set, &names, settlements)).flatten_ok().collect()
    }

    fn set_steps(&self, set: &[ContainerSpec], names: &BTreeMap<&str, Holder<'_>>, settlements: &[Settlement<'_>]) -> Result<Vec<Step>, DockerError> {
        let mut changes = set.iter().map(|spec| self.change(spec, names)).collect::<Result<Vec<_>, _>>()?;
        let is_lasting = !set.iter().any(ContainerSpec::is_temporary);
        let first = changes.iter().position(|change| is_lasting && matches!(change, Change::Install(_))).unwrap_or(changes.len());
        let stays = |change: &Change| matches!(change, Change::Keep { id, .. } if self.containers.get(id.as_str()).is_some_and(|container| container.state == State::Paused));
        let (paused, joining): (Vec<_>, Vec<_>) = changes.drain(first..).partition(stays);
        let ordered = changes.into_iter().chain(Change::joined(joining)).chain(paused).scan(None::<Resource>, |previous, change| {
            let waits = (!change.is_idle()).then(|| previous.replace(change.resources().first().clone())).flatten();
            let settling = settlements.iter().filter(|settlement| change.specs().any(|spec| concerns(settlement.replacement, spec))).map(Settlement::resource);
            let needs = settling.chain(self.requirements(&change)).chain(waits).collect();
            Some(Step { change, needs })
        });
        Ok(ordered.collect())
    }

    fn change(&self, spec: &ContainerSpec, names: &BTreeMap<&str, Holder<'_>>) -> Result<Change, DockerError> {
        let absent = spec.shared.iter().map(|network| network.name(&self.observed.project.namespace)).find(|name| !self.requests.contains_key(name) && !self.networks.contains_key(name.as_str()));
        absent.map_or(Ok(()), |name| Err(DockerError::missing(name)))?;
        let current = names.get(spec.name.as_str()).map(|holder| (*holder, None));
        let former = || Some((*names.get(spec.replaces.as_deref()?)?, Some(Difference::NAME)));
        let Some((Holder { container, is_revived }, renamed)) = current.or_else(former) else {
            return Ok(Change::Install(nev![Member { spec: spec.clone(), .. }]));
        };
        let id = container.id.clone();
        if container.state == State::Paused {
            return Ok(Change::Keep { id, spec: Box::new(spec.clone()), update: None, networks: None, files: None, run: None, interruption: Interruption::None });
        }
        let Comparison { differences, update } = spec.compare(container)?;
        let (files, revised) = split(self.edit(container, spec));
        let (networks, detached) = split(Membership::between(spec, container, |name| self.networks.get(name)?.id.as_deref()));
        let must_restart = self.policy.restarting.contains(&id).then_some(Difference::PendingRestart);
        let reasons = differences.into_iter().chain([renamed, detached, must_restart, revised].into_iter().flatten()).collect::<Vec<_>>();
        match reasons.as_slice() {
            [] => {
                let run = (!is_revived && files.is_none()).then(|| self.run(container, spec)).flatten();
                let mut left = networks.iter().flat_map(|Membership { joins, leaves }| joins.keys().chain(leaves));
                let interruption = if left.any(|network| container.addresses(network).next().is_some()) { Interruption::Connections } else { Interruption::default() };
                Ok(Change::Keep { id, spec: Box::new(spec.clone()), update: update.map(Box::new), networks, files, run, interruption })
            }
            _ => {
                let reasons = reasons.into_iter().chain(networks.map(|_| Difference::NETWORKS)).collect();
                Ok(Change::Install(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons, .. }]))
            }
        }
    }

    fn edit(&self, container: &Container, spec: &ContainerSpec) -> Result<Option<Edit>, Difference> {
        let is_read_only = container.inspection.host_config.as_ref().and_then(|host| host.readonly_rootfs) == Some(true);
        match self.observed.contents.get(&container.id).cloned().unwrap_or_default().update(spec)? {
            Some(edit) if container.is_running() && !is_read_only => Ok(Some(edit)),
            Some(_) => Err(Difference::Files),
            None => Ok(None),
        }
    }

    fn run(&self, container: &Container, spec: &ContainerSpec) -> Option<Run> {
        match &container.state {
            _ if !spec.started => None,
            State::Created | State::Refused(_) | State::Exited(_) => Some(Run::Start),
            State::Restarting(_) => Some(Run::Probe),
            State::Running => (!self.is_ready(container, spec)).then_some(Run::Probe),
            State::Paused | State::Removing(_) | State::Dead(_) => None,
        }
    }

    fn is_ready(&self, container: &Container, spec: &ContainerSpec) -> bool {
        let health = match spec.probe.check {
            Some(Check::Tcp(_) | Check::Http { .. } | Check::Grpc { .. }) => None,
            Some(Check::Command(_)) | None => container.inspection.state.as_ref().and_then(|state| state.health.as_ref()?.status),
        };
        let has_started_up = |at| Duration::try_from(self.observed.time.duration_since(at)).is_ok_and(|running| running > spec.probe.within);
        match health {
            Some(HealthStatusEnum::HEALTHY) => true,
            Some(HealthStatusEnum::STARTING | HealthStatusEnum::UNHEALTHY) => false,
            Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None if spec.probe.check.is_none() && spec.probe.port.is_none() =>
                spec.probe.min_ready.is_zero() || container.has_run_for(spec.probe.min_ready, self.observed.time),
            Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None => self.policy.ready.contains(&container.id) && (!container.has_restarted() || container.started.is_some_and(has_started_up)),
        }
    }

    pub(super) fn resolved(&self, step: Step) -> Result<Step, DockerError> {
        let Change::Install(members) = step.change else { return Ok(step) };
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let members = members.into_nonempty_iter().map(|member| {
            let predecessor = member.predecessor.as_ref().and_then(|id| self.containers.get(id.as_str()).copied());
            let order = member.spec.order_after(predecessor, &member.spec.body, is_alone, keeps_predecessor)?;
            Ok(Member { order, ..member })
        });
        Ok(Step { change: Change::Install(members.collect::<Result<NEVec<_>, DockerError>>()?), ..step })
    }

    // --- [PROVISIONS]

    pub(super) fn provisions(&self) -> BTreeMap<Resource, Change> { self.specs().flat_map(|spec| self.missing(spec)).map(|change| (change.resources().first().clone(), change)).collect() }

    fn missing(&self, spec: &ContainerSpec) -> impl Iterator<Item = Change> {
        let networks = spec.networks().filter_map(|(name, _)| self.requests.get(name)).filter(|request| !self.networks.contains_key(request.name.as_str()));
        let is_missing = |name: &str| !spec.existing_volumes.contains(name) && !self.volumes.contains_key(name);
        let volumes = volumes::stated(&self.observed.project, spec).filter(move |request| request.name.as_deref().is_some_and(is_missing)).map(|request| Change::CreateVolume(Box::new(request)));
        iter::once(Change::Pull(spec.image.clone())).chain(networks.map(|request| Change::CreateNetwork(Box::new(request.clone())))).chain(volumes)
    }

    fn requirements(&self, change: &Change) -> Vec<Resource> {
        let missing = change.specs().flat_map(|spec| self.missing(spec)).map(|provision| provision.resources().first().clone());
        match change {
            Change::Install(_) => missing.collect(),
            Change::Keep { networks: Some(Membership { joins, .. }), .. } => missing.filter(|resource| matches!(resource, Resource::Network(name) if joins.contains_key(name))).collect(),
            Change::Keep { .. } | Change::Pull(_) | Change::CreateNetwork(_) | Change::CreateVolume(_) | Change::Settle { .. } | Change::Remove(_) => Vec::new(),
        }
    }

    // --- [RELEASES]

    pub(super) fn orphans(&self, steps: &[Step], releases: &BTreeMap<String, Resource>) -> Vec<&'plan Container> {
        let namespace = &self.observed.project.namespace;
        let declared = self.specs().map(|spec| spec.name.as_str()).collect::<BTreeSet<_>>();
        let recorded = self.replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str());
        let staying = steps.iter().filter_map(|step| if let Change::Keep { id, .. } = &step.change { Some(id.as_str()) } else { None });
        let concerned = recorded.chain(staying).chain(releases.keys().map(String::as_str)).chain(self.policy.serving.iter().map(String::as_str)).collect::<BTreeSet<_>>();
        let is_separate = |container: &Container| [Label::Session, Label::Manager].into_iter().any(|label| namespace.value(container.labels(), label).is_some());
        let is_left = |container: &&Container| !(self.policy.keeps_undeclared || declared.contains(container.name.as_str()) || concerned.contains(container.id.as_str()) || is_separate(container));
        self.containers.values().copied().filter(is_left).sorted_by_key(|container| &container.name).collect()
    }

    pub(super) fn occupants(&self, change: &Change, releases: &BTreeMap<String, Resource>, moves: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let starts = matches!(change, Change::Install(_) | Change::Keep { run: Some(Run::Start), .. });
        let joins = starts || matches!(change, Change::Keep { networks: Some(_), .. });
        let entering = change.specs().filter(|spec| joins && spec.started).map(|spec| Occupancy::from(&spec.body.0)).collect::<Vec<_>>();
        let own = change.resources();
        let blocking = self.containers.values().filter(|container| container.is_active()).filter_map(|container| {
            let released = releases.get(&container.id).filter(|_| starts && entering.iter().any(|next| next.conflicts(container)));
            let vacated = || releases.get(&container.id).or_else(|| moves.get(&container.id)).filter(|_| entering.iter().any(|next| next.takes_address_of(container)));
            released.or_else(vacated)
        });
        blocking.filter(|release| own.iter().all(|resource| resource != *release)).cloned().collect()
    }

    pub(super) fn leftovers(&self, steps: &[Step], releases: &BTreeMap<String, Resource>) -> Result<Vec<Step>, DockerError> {
        let keeping = steps.iter().map(|step| step.change.members()).filter(|members| members.iter().any(|member| member.spec.keeps_predecessor));
        let kept = keeping.flatten().filter_map(|member| member.predecessor.as_deref()).collect::<BTreeSet<_>>();
        let removal = |container: &str| releases.get(container).filter(|_| !kept.contains(container));
        let mut leftovers = self.unused_networks(steps, removal);
        leftovers.extend(self.unused_volumes(removal)?);
        Ok(leftovers)
    }

    fn unused_networks<'release>(&self, steps: &[Step], removal: impl Fn(&str) -> Option<&'release Resource>) -> Vec<Step> {
        let is_unused = |name: &str, network: &Network| !self.policy.keeps_undeclared && !self.requests.contains_key(name) && self.observed.project.matches(network.labels.as_ref());
        let leaving = steps.iter().filter_map(|step| match &step.change {
            Change::Keep { id, networks: Some(Membership { leaves, .. }), .. } => Some((id.as_str(), (leaves, step.change.resources().first().clone()))),
            _ => None,
        });
        let leaving = leaving.collect::<BTreeMap<_, _>>();
        let removing = self.networks.iter().filter(|(name, network)| is_unused(name, network)).filter_map(|(&name, network)| {
            let id = network.id.clone()?;
            let departure = |member: &String| match leaving.get(member.as_str()) {
                Some((networks, change)) if networks.contains(name) => Some(change.clone()),
                Some(_) | None => removal(member).cloned(),
            };
            let needs = self.observed.network_members.get(&id)?.keys().map(departure).collect::<Option<_>>()?;
            Some(Step { change: Change::Remove(Removal::Network { name: name.to_owned(), id }), needs })
        });
        removing.collect()
    }

    fn unused_volumes<'release>(&self, removal: impl Fn(&str) -> Option<&'release Resource>) -> Result<Vec<Step>, DockerError> {
        let (observed, removed) = (self.observed, &self.policy.removed_volumes);
        let is_unread = |name: &&String| !self.volumes.contains_key(name.as_str()) && !observed.lacks_volume(name);
        removed.iter().find(is_unread).map_or(Ok(()), |name| Err(DockerError::missing(format!("volume {name}"))))?;
        let removing = removed.iter().filter_map(|name| self.volumes.get(name.as_str())).map(|&volume| {
            let conflict = |owner| Conflict { name: volume.name.clone(), owner };
            let declared = self.specs().find(|spec| spec.volumes().any(|mounted| mounted == volume.name)).map(|spec| ConflictOwner::VolumeUser(spec.name.clone()));
            let foreign = observed.project.conflict(Some(&volume.labels), ConflictOwner::Volume).filter(|_| !observed.project.matches(Some(&volume.labels)));
            let owner = foreign.or(declared);
            owner.map_or(Ok(()), |owner| Err(conflict(owner)))?;
            let users = observed.containers.iter().filter(|container| container.volumes().any(|mounted| mounted == volume.name));
            let needs = users.map(|user| removal(&user.id).cloned().ok_or_else(|| conflict(ConflictOwner::VolumeUser(user.name.clone()))));
            Ok::<_, Conflict>(Step { change: Change::Remove(Removal::Volume(Box::new(volume.clone()))), needs: needs.collect::<Result<_, _>>()? })
        });
        let (steps, conflicts): (Vec<_>, Vec<_>) = removing.partition_result();
        reject_conflicts(conflicts).map(|()| steps)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split<T: Default>(compared: Result<T, Difference>) -> (T, Option<Difference>) { compared.map_or_else(|difference| (T::default(), Some(difference)), |change| (change, None)) }

fn concerns(replacement: &Replacement, spec: &ContainerSpec) -> bool { spec.names().any(|name| replacement.concerns(name)) }

pub(super) fn moves(steps: &[Step]) -> BTreeMap<String, Resource> {
    let moving = steps.iter().filter_map(|step| match &step.change {
        Change::Keep { id, networks: Some(_), .. } => Some((id.clone(), step.change.resources().first().clone())),
        _ => None,
    });
    moving.collect()
}

pub(super) fn releases(settlements: &[Settlement<'_>], steps: &[Step]) -> impl Iterator<Item = (String, Resource)> {
    let settled = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.handover).1.iter().map(move |record| (record.id.clone(), settlement.resource())));
    let replaced = steps.iter().flat_map(|step| step.change.members().iter().filter_map(move |member| Some((member.predecessor.clone()?, step.change.resources().first().clone()))));
    settled.chain(replaced)
}
