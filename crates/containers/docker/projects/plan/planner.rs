use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, HealthStatusEnum, Network, NetworkCreateRequest, Volume, VolumeCreateRequest};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};

use super::{Change, Resource, Run, Step};
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::files::Edit;
use crate::containers::health::Check;
use crate::containers::{ContainerSpec, has_restarted, instant, is_active, is_completed, is_running, labels, status};
use crate::errors::{ConflictOwner, DockerError};
use crate::networks::{self, Membership, SharedNetwork};
use crate::projects::replacement::{Handover, Member, Occupancy, Phase, Record, Replacement, Succession};
use crate::projects::{Container, Label, Observation, Project};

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

    pub(super) fn manages(self, labels: Option<&HashMap<String, String>>) -> bool { self.covers(labels) && self.project.namespace.value(labels, Label::Invocation).is_none() }
}

#[derive(Clone, Copy)]
pub(super) struct Holder<'plan> {
    container: &'plan Container,
    is_revived: bool,
}

pub(super) struct Settlement<'plan> {
    replacement: &'plan Replacement,
    due: Handover,
}

impl Settlement<'_> {
    fn resource(&self) -> Resource { Resource::Replacement(self.replacement.name().to_owned()) }
}

pub(super) struct Planner<'plan> {
    pub(super) project: &'plan Project,
    pub(super) observed: &'plan Observation,
    pub(super) current: &'plan [Container],
    pub(super) ownership: Ownership<'plan>,
    pub(super) requests: BTreeMap<String, NetworkCreateRequest>,
    pub(super) networks: BTreeMap<&'plan str, &'plan Network>,
    pub(super) volumes: BTreeMap<&'plan str, &'plan Volume>,
    pub(super) containers: BTreeMap<&'plan str, &'plan Container>,
    sets: Vec<&'plan [ContainerSpec]>,
    replacements: Vec<Replacement>,
}

impl<'plan> Planner<'plan> {
    pub(super) fn new(project: &'plan Project, sets: Vec<&'plan [ContainerSpec]>, observed: &'plan Observation, current: &'plan [Container]) -> Self {
        let specs = || sets.iter().copied().flatten();
        let mut homes = iter::once(project).chain(specs().map(|spec| &spec.project)).filter_map(|owned| Some(owned.owner.as_ref()?.home.as_str()));
        let ownership = Ownership { project, home: observed.home.as_deref().or_else(|| homes.next()), is_teardown: specs().next().is_none() };
        let is_external = |network: &Network| project.external_network.is_some() && network.name == project.external_network || SharedNetwork::is_joined_by(project, network);
        let networks = observed.networks.iter().filter(|network| ownership.covers(network.labels.as_ref()) || is_external(network));
        let networks = networks.filter_map(|network| Some((network.name.as_deref()?, network))).collect();
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect();
        let managed = current.iter().filter(|container| ownership.manages(labels(&container.inspection)));
        let containers = managed.map(|container| (container.id.as_str(), container)).collect::<BTreeMap<_, _>>();
        let mut replacements = Replacement::read(project, containers.values().map(|&container| container.into()));
        replacements.retain(|replacement| specs().any(|spec| concerns(replacement, spec)));
        let requests = networks::requested(project, specs());
        Self { project, observed, current, ownership, requests, networks, volumes, containers, sets, replacements }
    }

    pub(super) fn specs(&self) -> impl Iterator<Item = &'plan ContainerSpec> { self.sets.iter().copied().flatten() }

    // --- [NAMES]

    fn names<'state>(&self, settlements: &[Settlement<'state>]) -> BTreeMap<&'state str, Holder<'plan>>
    where 'plan: 'state {
        let settling = settlements.iter().flat_map(|settlement| settlement.replacement.records()).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        let unchanged = self.containers.values().filter(|container| !settling.contains(container.id.as_str())).map(|container| (container.name.as_str(), Holder { container, is_revived: false }));
        let staying = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.due).0).flatten();
        let settled = staying.filter_map(|record| {
            let container = *self.containers.get(record.id.as_str())?;
            Some((record.name.as_str(), Holder { container, is_revived: record.role.was_running() }))
        });
        unchanged.chain(settled).collect()
    }

    // --- [SETTLEMENTS]

    pub(super) fn settlements(&self) -> Result<Vec<Settlement<'_>>, DockerError> {
        let settlements = self.replacements.iter().map(|replacement| Settlement { replacement, due: self.due(replacement) }).collect::<Vec<_>>();
        let names = self.names(&settlements);
        let settling = settlements.iter().map(|&Settlement { replacement, due }| match due {
            Handover::Keep if self.is_superseded(replacement, &names)? => Ok(Some(Settlement { replacement, due: self.succeeding(replacement)? })),
            Handover::Keep if replacement.phase == Phase::Kept => Ok(None),
            Handover::Keep | Handover::Complete | Handover::Archive | Handover::RollBack => Ok(Some(Settlement { replacement, due })),
        });
        settling.filter_map(Result::transpose).collect()
    }

    fn due(&self, replacement: &Replacement) -> Handover {
        match replacement.phase {
            Phase::Kept => Handover::Keep,
            Phase::Leaving(begun) => begun,
            Phase::Installed(next) if self.is_sound(replacement) => next,
            Phase::Installed(_) => Handover::RollBack,
        }
    }

    fn is_sound(&self, replacement: &Replacement) -> bool {
        let is_sound = |container: &ContainerInspectResponse| is_running(container) || is_completed(container) || status(container) == Some(ContainerStateStatusEnum::CREATED);
        !replacement.successors.is_empty() && replacement.successors.iter().all(|record| self.containers.get(record.id.as_str()).is_some_and(|container| is_sound(&container.inspection)))
    }

    fn is_superseded(&self, replacement: &Replacement, names: &BTreeMap<&str, Holder<'_>>) -> Result<bool, DockerError> {
        let concerned = self.sets.iter().filter(|set| set.iter().any(|spec| concerns(replacement, spec)));
        let steps = concerned.map(|set| self.set_steps(set, names, &[])).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        Ok(steps.iter().flat_map(|step| step.change.members()).any(|member| concerns(replacement, &member.spec)))
    }

    fn succeeding(&self, replacement: &Replacement) -> Result<Handover, DockerError> {
        let serves = |records: &[Record]| records.iter().any(|record| self.observed.serving.contains(&record.id));
        let retention = self.specs().filter(|spec| concerns(replacement, spec)).map(|spec| spec.retention).max().unwrap_or_default();
        match (serves(&replacement.successors), serves(&replacement.predecessors), retention.handover()) {
            (true, true, _) => Err(replacement.conflict(ConflictOwner::Serving)),
            (true, false, Handover::Keep) => Ok(Handover::Archive),
            (true, false, next) => Ok(next),
            (false, false, next @ (Handover::Complete | Handover::Archive)) if self.is_sound(replacement) => Ok(next),
            (false, ..) => Ok(Handover::RollBack),
        }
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
        let stays = |change: &Change| matches!(change, Change::Keep { id, .. } if self.containers.get(id.as_str()).is_some_and(|container| is_paused(&container.inspection)));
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
        let absent = spec.shared.iter().map(|network| network.name(&self.project.namespace)).find(|name| !self.requests.contains_key(name) && !self.networks.contains_key(name.as_str()));
        absent.map_or(Ok(()), |name| Err(DockerError::missing(name)))?;
        let current = names.get(spec.name.as_str()).map(|holder| (*holder, None));
        let former = || Some((*names.get(spec.replaces.as_deref()?)?, Some(Difference::NAME)));
        let Some((Holder { container, is_revived }, renamed)) = current.or_else(former) else {
            return Ok(Change::Install(nev![Member { spec: spec.clone(), .. }]));
        };
        let (id, inspection) = (container.id.clone(), &container.inspection);
        if is_paused(inspection) {
            return Ok(Change::Keep { id, spec: Box::new(spec.clone()), update: None, networks: None, files: None, run: None });
        }
        let Comparison { differences, update } = spec.compare(inspection)?;
        let (files, revised) = split(editable(container, spec));
        let (networks, detached) = split(Membership::between(spec, inspection, |name| self.networks.get(name)?.id.as_deref()));
        let must_restart = self.observed.pending_restart.contains(&id).then_some(Difference::PendingRestart);
        let reasons = differences.into_iter().chain([renamed, detached, must_restart, revised].into_iter().flatten()).collect::<Vec<_>>();
        match reasons.as_slice() {
            [] => {
                let run = (!is_revived && files.is_none()).then(|| self.run(container, spec)).transpose()?.flatten();
                Ok(Change::Keep { id, spec: Box::new(spec.clone()), update: update.map(Box::new), networks, files, run })
            }
            _ => {
                let reasons = reasons.into_iter().chain(networks.map(|_| Difference::NETWORKS)).collect();
                Ok(Change::Install(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons, .. }]))
            }
        }
    }

    fn run(&self, Container { id, inspection, .. }: &Container, spec: &ContainerSpec) -> Result<Option<Run>, DockerError> {
        let Some(status) = status(inspection).filter(|_| spec.started) else { return Ok(None) };
        match status {
            ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED => Ok(Some(Run::Start)),
            ContainerStateStatusEnum::RESTARTING => Ok(Some(Run::Probe)),
            ContainerStateStatusEnum::RUNNING => is_ready(inspection, spec, self.observed.ready.contains(id), self.observed.time).map(|is_ready| (!is_ready).then_some(Run::Probe)),
            ContainerStateStatusEnum::EMPTY | ContainerStateStatusEnum::PAUSED | ContainerStateStatusEnum::REMOVING | ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::STOPPING => Ok(None),
        }
    }

    pub(super) fn resolved(&self, step: Step) -> Result<Step, DockerError> {
        let Change::Install(members) = step.change else { return Ok(step) };
        let retention = members.nonempty_iter().map(|member| member.spec.retention).max();
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let members = members.into_nonempty_iter().map(|member| {
            let predecessor = member.predecessor.as_ref().and_then(|id| self.containers.get(id.as_str()));
            let succession = Succession::new((is_alone && member.spec.started).then_some(&member.spec.body), predecessor.map(|predecessor| &predecessor.inspection));
            let is_admitted = predecessor.is_none_or(|predecessor| retention.admits(succession, &predecessor.inspection));
            is_admitted.ok_or_else(|| DockerError::Unretainable { name: member.spec.name.clone() })?;
            Ok(Member { succession, ..member })
        });
        Ok(Step { change: Change::Install(members.collect::<Result<NEVec<_>, DockerError>>()?), ..step })
    }

    // --- [PROVISIONS]

    pub(super) fn provisions(&self) -> BTreeMap<Resource, Change> { self.specs().flat_map(|spec| self.missing(spec)).map(|change| (change.resources().first().clone(), change)).collect() }

    fn missing(&self, spec: &ContainerSpec) -> impl Iterator<Item = Change> {
        let networks = spec.networks().filter_map(|(name, _)| self.requests.get(name)).filter(|request| !self.networks.contains_key(request.name.as_str()));
        let volumes = spec.volumes().filter(|volume| !spec.existing_volumes.contains(*volume) && !self.volumes.contains_key(volume)).map(|volume| {
            let labels = self.project.volume_labels(&spec.identity);
            Change::CreateVolume(Box::new(VolumeCreateRequest { name: Some(volume.to_owned()), labels: Some(labels), ..VolumeCreateRequest::default() }))
        });
        iter::once(Change::Pull(spec.image.clone())).chain(networks.map(|request| Change::CreateNetwork(Box::new(request.clone())))).chain(volumes)
    }

    fn requirements(&self, change: &Change) -> Vec<Resource> {
        let missing = change.specs().flat_map(|spec| self.missing(spec)).map(|provision| provision.resources().first().clone());
        match change {
            Change::Install(_) => missing.collect(),
            Change::Keep { networks: Some(Membership { joins, .. }), .. } => missing.filter(|resource| matches!(resource, Resource::Network(name) if joins.contains_key(name))).collect(),
            Change::Keep { .. } | Change::Pull(_) | Change::CreateNetwork(_) | Change::CreateVolume(_) | Change::Settle { .. } | Change::Remove { .. } => Vec::new(),
        }
    }

    // --- [RELEASES]

    pub(super) fn orphans(&self, steps: &[Step], releases: &BTreeMap<String, Resource>) -> Vec<(String, Resource)> {
        let declared = self.specs().map(|spec| spec.name.as_str()).collect::<BTreeSet<_>>();
        let recorded = self.replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str());
        let staying = steps.iter().filter_map(|step| if let Change::Keep { id, .. } = &step.change { Some(id.as_str()) } else { None });
        let concerned = recorded.chain(staying).chain(releases.keys().map(String::as_str)).chain(self.observed.serving.iter().map(String::as_str)).collect::<BTreeSet<_>>();
        let is_separate = |container: &Container| [Label::Session, Label::Manager].into_iter().any(|label| self.project.namespace.value(labels(&container.inspection), label).is_some());
        let is_left = |container: &&&Container| !(self.observed.retain_others || declared.contains(container.name.as_str()) || concerned.contains(container.id.as_str()) || is_separate(container));
        self.containers.values().filter(is_left).sorted_by_key(|container| &container.name).map(|container| (container.id.clone(), Resource::Container(container.name.clone()))).collect()
    }

    pub(super) fn occupants(&self, change: &Change, releases: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let starts = matches!(change, Change::Install(_) | Change::Keep { run: Some(Run::Start), .. });
        let entering = change.specs().filter(|spec| starts && spec.started).map(|spec| Occupancy::from(&spec.body)).collect::<Vec<_>>();
        let own = change.resources();
        let present = self.containers.values().filter(|container| container.inspection.state.is_none() || is_active(&container.inspection));
        let leaving = present.filter_map(|container| Some((&container.inspection, releases.get(&container.id)?)));
        let blocking = leaving.filter(|(container, release)| own.iter().all(|resource| resource != *release) && entering.iter().any(|next| next.conflicts(container)));
        blocking.map(|(_, release)| release.clone()).collect()
    }

    pub(super) fn unused_networks(&self, releases: &BTreeMap<String, Resource>) -> Vec<Step> {
        let unused = self.networks.iter().filter(|(name, network)| !self.observed.retain_others && !self.requests.contains_key(**name) && self.project.matches(network.labels.as_ref()));
        let removing = unused.filter_map(|(name, network)| {
            let id = network.id.as_ref()?;
            let needs = self.observed.network_members.get(id)?.iter().map(|member| releases.get(member).cloned()).collect::<Option<_>>()?;
            Some(Step { change: Change::Remove { resource: Resource::Network((*name).to_owned()), id: id.clone() }, needs })
        });
        removing.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

fn split<T: Default>(compared: Result<T, Difference>) -> (T, Option<Difference>) { compared.map_or_else(|difference| (T::default(), Some(difference)), |change| (change, None)) }

fn is_paused(container: &ContainerInspectResponse) -> bool { status(container) == Some(ContainerStateStatusEnum::PAUSED) }

fn editable(Container { inspection, contents, .. }: &Container, spec: &ContainerSpec) -> Result<Option<Edit>, Difference> {
    let is_read_only = inspection.host_config.as_ref().and_then(|host| host.readonly_rootfs) == Some(true);
    match contents.update(spec)? {
        Some(edit) if is_running(inspection) && !is_read_only => Ok(Some(edit)),
        Some(_) => Err(Difference::Files),
        None => Ok(None),
    }
}

fn is_ready(container: &ContainerInspectResponse, spec: &ContainerSpec, was_ready: bool, now: Timestamp) -> Result<bool, DockerError> {
    let state = container.state.as_ref();
    let health = match spec.probe.check {
        Some(Check::Tcp(_) | Check::Http { .. }) => None,
        Some(Check::Command(_)) | None => state.and_then(|state| state.health.as_ref()?.status),
    };
    let is_past_starting = |at: Timestamp| Duration::try_from(now.duration_since(at)).is_ok_and(|running| running > spec.probe.within);
    match health {
        Some(HealthStatusEnum::HEALTHY) => Ok(true),
        Some(HealthStatusEnum::STARTING | HealthStatusEnum::UNHEALTHY) => Ok(false),
        Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None if spec.probe.check.is_none() && spec.probe.port.is_none() => Ok(true),
        Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None if !was_ready => Ok(false),
        Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None =>
            Ok(!has_restarted(container)? || instant("start of a container", state.and_then(|state| state.started_at.as_deref()))?.is_some_and(is_past_starting)),
    }
}

// --- [SETTLEMENTS]

fn concerns(replacement: &Replacement, spec: &ContainerSpec) -> bool { spec.names().any(|name| replacement.concerns(name)) }

pub(super) fn releases(settlements: &[Settlement<'_>], steps: &[Step]) -> BTreeMap<String, Resource> {
    let settled = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.due).1.iter().map(move |record| (record.id.clone(), settlement.resource())));
    let replaced = steps.iter().flat_map(|step| step.change.members().iter().filter_map(move |member| Some((member.predecessor.clone()?, step.change.resources().first().clone()))));
    settled.chain(replaced).collect()
}

pub(super) fn settling(settlements: &[Settlement<'_>]) -> impl Iterator<Item = Step> {
    let named = settlements.iter().map(|settlement| (settlement.replacement.name().to_owned(), (settlement.replacement.id.clone(), settlement.due)));
    let settling = named.into_grouping_map().collect::<BTreeMap<_, _>>();
    settling.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).map(|(name, transactions)| Step { change: Change::Settle { name, transactions }, .. })
}
