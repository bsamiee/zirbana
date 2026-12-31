use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{HealthStatusEnum, Network, NetworkCreateRequest, Volume};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use petgraph::algo::condensation;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;

use super::{Adjustment, Change, Desired, Interruption, Plan, Provision, Removal, Step, with_prerequisites};
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::specification::ContainerSpec;
use crate::containers::{Container, State, files::Edit, health::Check, succession::Occupancy};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::{self, Membership};
use crate::ownership::{Conflict, ConflictReason, Label, Project, Resource, SharedNetwork};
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

struct Settlement<'plan> {
    replacement: &'plan Replacement,
    handover: Handover,
}

impl Settlement<'_> {
    fn resource(&self) -> Resource { Resource::Replacement(self.replacement.name().to_owned()) }
}

enum Departure {
    Ends,
    StaysAside,
    Leaves(BTreeSet<String>),
}

pub(super) struct Planner<'plan> {
    pub(super) project: &'plan Project,
    pub(super) desired: &'plan Desired,
    pub(super) observed: &'plan Observation,
    pub(super) ownership: Ownership<'plan>,
    pub(super) requests: BTreeMap<String, NetworkCreateRequest>,
    pub(super) networks: BTreeMap<&'plan str, &'plan Network>,
    pub(super) volumes: BTreeMap<&'plan str, &'plan Volume>,
    pub(super) containers: BTreeMap<&'plan str, &'plan Container>,
    replacements: Vec<Replacement>,
}

impl<'plan> Planner<'plan> {
    pub(super) fn new(project: &'plan Project, desired: &'plan Desired, observed: &'plan Observation) -> Self {
        let specs = || desired.containers.iter().flatten();
        let mut homes = iter::once(&project.owner).chain(specs().map(|spec| &spec.owner)).filter_map(|owner| Some(owner.as_ref()?.home.as_str()));
        let ownership = Ownership { project, home: desired.home.as_deref().or_else(|| homes.next()), is_teardown: specs().next().is_none() };
        let is_external = |network: &Network| project.external_network.is_some() && network.name == project.external_network || SharedNetwork::is_joined_by(project, network);
        let networks = observed.networks.iter().filter(|network| ownership.covers(network.labels.as_ref()) || is_external(network));
        let networks = networks.filter_map(|network| Some((network.name.as_deref()?, network))).collect();
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect();
        let containers = observed.containers.iter().filter(|container| ownership.manages(container.labels())).map(|container| (container.id.as_str(), container)).collect::<BTreeMap<_, _>>();
        let mut replacements = Replacement::read(containers.values().filter_map(|container| Record::inspected(project, container)));
        replacements.retain(|replacement| specs().any(|spec| concerns(replacement, spec)));
        let requests = networks::requested(project, specs());
        Self { project, desired, observed, ownership, requests, networks, volumes, containers, replacements }
    }

    pub(super) fn specs(&self) -> impl Iterator<Item = &'plan ContainerSpec> { self.desired.containers.iter().flatten() }

    pub(super) fn plan(&self) -> Result<Plan, DockerError> {
        reject_conflicts(self.conflicts()?)?;
        let settlements = self.settlements()?;
        let changing = self.steps(&self.desired.containers, &settlements)?;
        let begun = departures(&settlements, &changing);
        let orphans = self.orphans(&changing, &begun);
        let removed = || orphans.iter().map(|container| (container.id.clone(), (Resource::Container(container.name.clone()), Departure::Ends)));
        let begun = begun.into_iter().chain(removed()).collect();
        let waiting = self.settling(&settlements).chain(changing).map(|step| Step { needs: &step.needs | &self.occupants(&step, &begun), ..step });
        let steps = order_steps(waiting.collect()).into_iter().map(|step| self.resolved(step)).collect::<Result<Vec<_>, _>>()?;

        let provisions = self.specs().flat_map(|spec| self.missing(spec)).map(|step| (step.resources.first().clone(), step)).collect::<BTreeMap<_, _>>();
        let arriving = steps.iter().filter(|step| step.members().iter().any(|member| member.predecessor.is_none())).map(|step| step.resources.first().clone()).collect::<BTreeSet<_>>();
        let (blocking, superseded): (Vec<_>, Vec<_>) = orphans.iter().partition_map(|&container| {
            let removal = Step::new(Resource::Container(container.name.clone()), Change::Remove(Removal::Container(Box::new(container.clone()))));
            let removal = Step { interruption: if container.is_active() { Interruption::Service } else { Interruption::None }, ..removal };
            let mut blocked = steps.iter().filter(|step| removal.provides(&step.needs)).peekable();
            match blocked.peek() {
                None => Either::Right(Step { needs: arriving.clone(), ..removal }),
                Some(_) => Either::Left(Step { needs: blocked.flat_map(|step| &step.needs).filter(|need| provisions.contains_key(*need)).cloned().collect(), ..removal }),
            }
        });
        let ended = departures(&settlements, &steps).into_iter().chain(removed()).collect();
        let leftovers = self.unused_networks(&ended).into_iter().chain(self.unused_volumes(&ended)?).collect::<Vec<_>>();
        let ordered = blocking.into_iter().chain(steps).chain(superseded).chain(leftovers).collect();
        Ok(Plan { steps: with_prerequisites(&provisions.into_values().collect::<Vec<_>>(), ordered) })
    }

    // --- [NAMES]

    fn names<'state>(&self, settlements: &[Settlement<'state>]) -> BTreeMap<&'state str, &'plan Container>
    where 'plan: 'state {
        let settling = settlements.iter().flat_map(|settlement| settlement.replacement.records()).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        let unchanged = self.containers.values().filter(|container| !settling.contains(container.id.as_str())).map(|&container| (container.name.as_str(), container));
        let staying = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.handover).0);
        let settled = staying.filter_map(|record| Some((record.name.as_str(), *self.containers.get(record.id.as_str())?)));
        unchanged.chain(settled).collect()
    }

    // --- [SETTLEMENTS]

    fn settlements(&self) -> Result<Vec<Settlement<'_>>, DockerError> {
        let (kept, mut settlements): (Vec<_>, Vec<_>) = self.replacements.iter().partition_map(|replacement| match replacement.stage {
            Stage::Kept => Either::Left(replacement),
            Stage::Begun(handover) => Either::Right(Settlement { replacement, handover }),
            Stage::Ready => Either::Right(Settlement { replacement, handover: if self.is_sound(replacement) { Handover::Complete } else { Handover::RollBack } }),
        });
        let concerned = self.desired.containers.iter().filter(|set| kept.iter().any(|replacement| set.iter().any(|spec| concerns(replacement, spec))));
        let steps = self.steps(concerned, &settlements)?;
        let superseded = kept.into_iter().filter(|replacement| steps.iter().flat_map(Step::members).any(|member| concerns(replacement, &member.spec)));
        let superseded = superseded.map(|replacement| Ok::<_, DockerError>(Settlement { replacement, handover: self.succeeding(replacement)? }));
        settlements.extend(superseded.collect::<Result<Vec<_>, _>>()?);
        Ok(settlements)
    }

    fn is_sound(&self, replacement: &Replacement) -> bool {
        let is_sound = |container: &&Container| container.is_running() || container.is_completed() || container.state == State::Created;
        replacement.successors.iter().all(|record| self.containers.get(record.id.as_str()).is_some_and(is_sound))
    }

    fn succeeding(&self, replacement: &Replacement) -> Result<Handover, DockerError> {
        let serves = |records: &[Record]| records.iter().any(|record| self.desired.serving.contains(&record.id));
        let is_kept = || self.specs().any(|spec| spec.keeps_predecessor && concerns(replacement, spec));
        match (serves(&replacement.successors), serves(&replacement.predecessors)) {
            (true, true) => Err(replacement.conflict(ConflictReason::Serving)),
            (true, false) => Ok(Handover::Complete),
            (false, false) if !is_kept() && self.is_sound(replacement) => Ok(Handover::Complete),
            (false, _) => Ok(Handover::RollBack),
        }
    }

    fn settling(&self, settlements: &[Settlement<'_>]) -> impl Iterator<Item = Step> {
        let is_active = |records: &[Record]| records.iter().any(|record| self.containers.get(record.id.as_str()).is_some_and(|container| container.is_active()));
        let settled = settlements.iter().map(|settlement| {
            let (staying, leaving) = settlement.replacement.sides(settlement.handover);
            let interruption = match (is_active(leaving), is_active(staying)) {
                (false, _) => Interruption::None,
                (true, true) => Interruption::Connections,
                (true, false) => Interruption::Service,
            };
            (settlement.resource(), (interruption, (settlement.replacement.id.clone(), settlement.handover)))
        });
        settled.into_group_map().into_iter().collect::<BTreeMap<_, _>>().into_iter().map(|(resource, settled)| {
            let (interruptions, transactions): (Vec<_>, _) = settled.into_iter().unzip();
            Step { interruption: interruptions.into_iter().max().unwrap_or_default(), ..Step::new(resource, Change::Settle(transactions)) }
        })
    }

    // --- [CONTAINERS]

    fn steps<'set>(&self, sets: impl IntoIterator<Item = &'set NEVec<ContainerSpec>>, settlements: &[Settlement<'_>]) -> Result<Vec<Step>, DockerError> {
        let names = self.names(settlements);
        sets.into_iter().map(|set| self.set_steps(set, &names, settlements)).flatten_ok().collect()
    }

    fn set_steps(&self, set: &NEVec<ContainerSpec>, names: &BTreeMap<&str, &Container>, settlements: &[Settlement<'_>]) -> Result<Vec<Step>, DockerError> {
        let mut steps = set.iter().map(|spec| self.step(spec, names)).collect::<Result<Vec<_>, _>>()?;
        let is_lasting = !set.iter().any(|spec| spec.is_temporary(&self.project.namespace));
        let first = steps.iter().position(|step| is_lasting && matches!(step.change, Change::Install(_))).unwrap_or(steps.len());
        let stays = |step: &Step| matches!(&step.change, Change::Keep { id, .. } if self.containers.get(id.as_str()).is_some_and(|container| container.state == State::Paused));
        let (paused, joining): (Vec<_>, Vec<_>) = steps.drain(first..).partition(stays);
        let ordered = steps.into_iter().chain(Step::joined(joining)).chain(paused).scan(None::<Resource>, |previous, step| {
            let waits = (!step.is_unchanged()).then(|| previous.replace(step.resources.first().clone())).flatten();
            let settling = settlements.iter().filter(|settlement| step.change.specs().any(|spec| concerns(settlement.replacement, spec))).map(Settlement::resource);
            let needs = settling.chain(self.requirements(&step.change)).chain(waits).collect();
            Some(Step { needs, ..step })
        });
        Ok(ordered.collect())
    }

    fn step(&self, spec: &ContainerSpec, names: &BTreeMap<&str, &Container>) -> Result<Step, DockerError> {
        let absent = spec.shared.iter().map(|network| network.name(&self.project.namespace)).find(|name| !self.requests.contains_key(name) && !self.networks.contains_key(name.as_str()));
        absent.map_or(Ok(()), |name| Err(DockerError::missing(name)))?;
        let changed = |change| Step::new(Resource::Container(spec.name.clone()), change);
        let installed = |predecessor, reasons| changed(Change::Install(nev![Member { spec: spec.clone(), predecessor, reasons, .. }]));
        let current = names.get(spec.name.as_str()).map(|&container| (container, None));
        let former = || Some((*names.get(spec.replaces.as_deref()?)?, Some(Difference::NAME)));
        let Some((container, renamed)) = current.or_else(former) else { return Ok(installed(None, Vec::new())) };
        let kept = |adjustments| changed(Change::Keep { id: container.id.clone(), spec: Box::new(spec.clone()), adjustments });
        if container.state == State::Paused {
            return Ok(kept(Vec::new()));
        }
        let Comparison { differences, update } = spec.compare(self.project, container)?;
        let (files, revised) = split(self.edit(container, spec));
        let (networks, detached) = split(Membership::between(spec, container, |name| self.networks.get(name)?.id.as_deref()));
        let must_restart = self.desired.restarting.contains(&container.id).then_some(Difference::PendingRestart);
        let reasons = differences.into_iter().chain([renamed, detached, must_restart, revised].into_iter().flatten()).collect::<Vec<_>>();
        if !reasons.is_empty() {
            return Ok(installed(Some(container.id.clone()), reasons.into_iter().chain(networks.map(|_| Difference::NETWORKS)).collect()));
        }
        let run = if files.is_none() { self.run(container, spec) } else { None };
        let mut touched = networks.iter().flat_map(|Membership { joins, leaves }| joins.keys().chain(leaves));
        let interruption = if touched.any(|network| container.addresses(network).next().is_some()) { Interruption::Connections } else { Interruption::None };
        let adjustments = [update.map(|limits| Adjustment::Limits(Box::new(limits))), networks.map(Adjustment::Networks), files.map(Adjustment::Files), run];
        Ok(Step { interruption, ..kept(adjustments.into_iter().flatten().collect()) })
    }

    fn edit(&self, container: &Container, spec: &ContainerSpec) -> Result<Option<Edit>, Difference> {
        let is_read_only = container.inspection.host_config.as_ref().and_then(|host| host.readonly_rootfs) == Some(true);
        match self.observed.contents.get(&container.id).cloned().unwrap_or_default().update(spec)? {
            Some(edit) if container.is_running() && !is_read_only => Ok(Some(edit)),
            Some(_) => Err(Difference::Files),
            None => Ok(None),
        }
    }

    fn run(&self, container: &Container, spec: &ContainerSpec) -> Option<Adjustment> {
        match &container.state {
            _ if !spec.started => None,
            State::Created | State::Refused(_) | State::Exited(_) => Some(Adjustment::Start),
            State::Restarting(_) => Some(Adjustment::Probe),
            State::Running => (!self.is_ready(container, spec)).then_some(Adjustment::Probe),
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
            Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE) | None =>
                self.desired.ready.contains(&container.id) && (!container.has_restarted() || container.started.is_some_and(has_started_up)),
        }
    }

    fn resolved(&self, step: Step) -> Result<Step, DockerError> {
        let Change::Install(members) = step.change else { return Ok(step) };
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let members = members.into_nonempty_iter().map(|member| {
            let predecessor = member.predecessor.as_ref().and_then(|id| self.containers.get(id.as_str()).copied());
            let order = member.spec.order_after(predecessor, &member.spec.body, is_alone, keeps_predecessor)?;
            Ok(Member { order, ..member })
        });
        let members = members.collect::<Result<NEVec<_>, DockerError>>()?;
        let interruption = members.iter().map(|member| member.order.into()).max().unwrap_or_default();
        Ok(Step { change: Change::Install(members), interruption, ..step })
    }

    // --- [PROVISIONS]

    fn missing(&self, spec: &ContainerSpec) -> impl Iterator<Item = Step> {
        let provided = |resource, provision| Step::new(resource, Change::Provide(provision));
        let image = provided(Resource::Image(spec.image.reference.whole()), Provision::Image(spec.image.clone()));
        let networks = spec.networks().filter_map(|(name, _)| self.requests.get(name)).filter(|request| !self.networks.contains_key(request.name.as_str()));
        let is_missing = |name: &String| !spec.existing_volumes.contains(name) && !self.volumes.contains_key(name.as_str());
        let volumes = volumes::stated(self.project, spec).filter_map(move |request| Some((request.name.clone().filter(is_missing)?, request)));
        iter::once(image)
            .chain(networks.map(move |request| provided(Resource::Network(request.name.clone()), Provision::Network(Box::new(request.clone())))))
            .chain(volumes.map(move |(name, request)| provided(Resource::Volume(name), Provision::Volume(Box::new(request)))))
    }

    fn requirements(&self, change: &Change) -> Vec<Resource> {
        let missing = change.specs().flat_map(|spec| self.missing(spec)).map(|provision| provision.resources.first().clone());
        match change {
            Change::Install(_) => missing.collect(),
            Change::Keep { adjustments, .. } => {
                let joins = adjustments.iter().filter_map(Adjustment::membership).flat_map(|membership| membership.joins.keys()).collect::<BTreeSet<_>>();
                missing.filter(|resource| matches!(resource, Resource::Network(name) if joins.contains(name))).collect()
            }
            Change::Provide(_) | Change::Settle(_) | Change::Remove(_) => Vec::new(),
        }
    }

    // --- [DEPARTURES]

    fn orphans(&self, steps: &[Step], departures: &BTreeMap<String, (Resource, Departure)>) -> Vec<&'plan Container> {
        let namespace = &self.project.namespace;
        let declared = self.specs().map(|spec| spec.name.as_str()).collect::<BTreeSet<_>>();
        let recorded = self.replacements.iter().flat_map(Replacement::records).map(|record| &record.id);
        let staying = steps.iter().filter_map(|step| if let Change::Keep { id, .. } = &step.change { Some(id) } else { None });
        let concerned = recorded.chain(staying).chain(departures.keys()).chain(&self.desired.serving).collect::<BTreeSet<_>>();
        let is_separate = |container: &Container| [Label::Session, Label::Manager].into_iter().any(|label| namespace.value(container.labels(), label).is_some());
        let is_left = |container: &&Container| !(self.desired.keeps_undeclared || declared.contains(container.name.as_str()) || concerned.contains(&container.id) || is_separate(container));
        self.containers.values().copied().filter(is_left).sorted_by_key(|container| &container.name).collect()
    }

    fn occupants(&self, step: &Step, departures: &BTreeMap<String, (Resource, Departure)>) -> BTreeSet<Resource> {
        let (starts, joins) = match &step.change {
            Change::Install(_) => (true, true),
            Change::Keep { adjustments, .. } => (adjustments.contains(&Adjustment::Start), adjustments.iter().any(|adjustment| matches!(adjustment, Adjustment::Start | Adjustment::Networks(_)))),
            Change::Provide(_) | Change::Settle(_) | Change::Remove(_) => (false, false),
        };
        let entering = step.change.specs().filter(|spec| joins && spec.started).map(|spec| Occupancy::from(&spec.body.0)).collect::<Vec<_>>();
        let blocking = self.containers.values().filter(|container| container.is_active()).filter_map(|container| {
            let (by, departure) = departures.get(&container.id)?;
            let frees_all = starts && !matches!(departure, Departure::Leaves(_));
            entering.iter().any(|next| next.takes_address_of(container) || frees_all && next.conflicts(container)).then_some(by)
        });
        blocking.filter(|by| step.resources.iter().all(|resource| resource != *by)).cloned().collect()
    }

    fn unused_networks(&self, departures: &BTreeMap<String, (Resource, Departure)>) -> Vec<Step> {
        let is_unused = |name: &str, network: &Network| !self.desired.keeps_undeclared && !self.requests.contains_key(name) && self.project.matches(network.labels.as_ref());
        let removing = self.networks.iter().filter(|(name, network)| is_unused(name, network)).filter_map(|(&name, network)| {
            let id = network.id.clone()?;
            let left_by = |member: &String| match departures.get(member)? {
                (by, Departure::Ends) => Some(by.clone()),
                (by, Departure::Leaves(networks)) => networks.contains(name).then(|| by.clone()),
                (_, Departure::StaysAside) => None,
            };
            let needs = self.observed.network_members.get(&id)?.keys().map(left_by).collect::<Option<_>>()?;
            Some(Step { needs, ..Step::new(Resource::Network(name.to_owned()), Change::Remove(Removal::Network { name: name.to_owned(), id })) })
        });
        removing.collect()
    }

    fn unused_volumes(&self, departures: &BTreeMap<String, (Resource, Departure)>) -> Result<Vec<Step>, DockerError> {
        let (observed, removed) = (self.observed, &self.desired.removed_volumes);
        let is_unread = |name: &&String| !self.volumes.contains_key(name.as_str()) && !observed.lacks_volume(name);
        removed.iter().find(is_unread).map_or(Ok(()), |name| Err(DockerError::missing(format!("volume {name}"))))?;
        let removing = removed.iter().filter_map(|name| self.volumes.get(name.as_str())).map(|&volume| {
            let resource = Resource::Volume(volume.name.clone());
            let declared = self.specs().find(|spec| spec.volumes().any(|mounted| mounted == volume.name)).map(|spec| ConflictReason::User(spec.name.clone()));
            let foreign = self.project.conflict(Some(&volume.labels), None).filter(|_| !self.project.matches(Some(&volume.labels)));
            Conflict::over(resource.clone(), foreign.or(declared))?;
            let users = observed.containers.iter().filter(|container| container.volumes().any(|mounted| mounted == volume.name));
            let needs = users.map(|user| match departures.get(&user.id) {
                Some((by, Departure::Ends)) => Ok(by.clone()),
                Some((_, Departure::StaysAside | Departure::Leaves(_))) | None => Err(Conflict { resource: resource.clone(), reason: ConflictReason::User(user.name.clone()) }),
            });
            let needs = needs.collect::<Result<_, _>>()?;
            Ok::<_, Conflict>(Step { needs, ..Step::new(resource, Change::Remove(Removal::Volume(Box::new(volume.clone())))) })
        });
        let (steps, conflicts): (Vec<_>, Vec<_>) = removing.partition_result();
        reject_conflicts(conflicts).map(|()| steps)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Change {
    fn specs(&self) -> impl Iterator<Item = &ContainerSpec> {
        let (members, kept) = match self {
            Self::Install(members) => (Some(members), None),
            Self::Keep { spec, .. } => (None, Some(&**spec)),
            Self::Provide(_) | Self::Settle(_) | Self::Remove(_) => (None, None),
        };
        members.into_iter().flatten().map(|member| &member.spec).chain(kept)
    }
}

impl Adjustment {
    const fn membership(&self) -> Option<&Membership> { if let Self::Networks(membership) = self { Some(membership) } else { None } }
}

impl Step {
    fn new(resource: Resource, change: Change) -> Self { Self { resources: nev![resource], change, .. } }

    fn joined(steps: Vec<Self>) -> Option<Self> {
        let resources = NEVec::try_from_vec(steps.iter().flat_map(|step| &step.resources).cloned().collect())?;
        let needs = steps.iter().flat_map(|step| &step.needs).filter(|need| resources.iter().all(|own| own != *need)).cloned().collect();
        let members = steps.into_iter().flat_map(|step| match step.change {
            Change::Install(members) => members.into(),
            Change::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency], .. }],
            Change::Provide(_) | Change::Settle(_) | Change::Remove(_) => Vec::new(),
        });
        Some(Self { resources, change: Change::Install(NEVec::try_from_vec(members.collect())?), needs, .. })
    }
}

fn split<T: Default>(compared: Result<T, Difference>) -> (T, Option<Difference>) { compared.map_or_else(|difference| (T::default(), Some(difference)), |change| (change, None)) }

fn concerns(replacement: &Replacement, spec: &ContainerSpec) -> bool { spec.names().any(|name| replacement.concerns(name)) }

fn departures(settlements: &[Settlement<'_>], steps: &[Step]) -> BTreeMap<String, (Resource, Departure)> {
    let settled = settlements.iter().flat_map(|settlement| settlement.replacement.sides(settlement.handover).1.iter().map(move |record| (record.id.clone(), (settlement.resource(), Departure::Ends))));
    let changed = steps.iter().flat_map(|step| {
        let departing = match &step.change {
            Change::Install(members) => {
                let is_kept = members.iter().any(|member| member.spec.keeps_predecessor);
                members.iter().filter_map(|member| Some((member.predecessor.clone()?, if is_kept { Departure::StaysAside } else { Departure::Ends }))).collect()
            }
            Change::Keep { id, adjustments, .. } => adjustments.iter().filter_map(Adjustment::membership).map(|membership| (id.clone(), Departure::Leaves(membership.leaves.clone()))).collect(),
            Change::Provide(_) | Change::Settle(_) | Change::Remove(_) => Vec::new(),
        };
        departing.into_iter().map(|(id, departure)| (id, (step.resources.first().clone(), departure)))
    });
    settled.chain(changed).collect()
}

fn order_steps(steps: Vec<Step>) -> Vec<Step> {
    let producers = steps.iter().enumerate().flat_map(|(position, step)| step.resources.iter().map(move |resource| (resource, position))).collect::<BTreeMap<_, _>>();
    let waits = steps.iter().enumerate().flat_map(|(target, step)| {
        let needed = step.needs.iter().filter_map(|need| producers.get(need).copied());
        needed.map(move |source| Element::Edge { source, target, weight: () })
    });
    let waits = waits.collect::<Vec<_>>();
    let graph = DiGraph::<Step, ()>::from_elements(steps.into_iter().map(|weight| Element::Node { weight }).chain(waits));
    let (components, _) = condensation(graph, false).into_nodes_edges();
    let joined = components.into_iter().rev().filter_map(|component| match <[Step; 1]>::try_from(component.weight) {
        Ok([step]) => Some(step),
        Err(waiting) => Step::joined(waiting),
    });
    joined.collect()
}
