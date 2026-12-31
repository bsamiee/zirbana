use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerSummary, HealthStatusEnum, Network, NetworkCreateRequest, Volume};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use petgraph::algo::condensation;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;
use uuid::Uuid;

use super::{Adjustment, Change, Desired, Interruption, Plan, Step};
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::specification::ContainerSpec;
use crate::containers::{Container, State, files::Edit, health::Check, names, succession::Occupancy};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::{self, Membership};
use crate::ownership::{Conflict, ConflictReason, Label, Project, Resource, SharedNetwork};
use crate::projects::Observation;
use crate::projects::replacement::{Handover, Member, Record, Replacement, Stage};
use crate::volumes;

// --- [TYPES] ---------------------------------------------------------------------------

enum Departure<'step> {
    Ends,
    StaysAside,
    Leaves(&'step BTreeSet<String>),
}

pub(super) struct Planner<'plan> {
    project: &'plan Project,
    desired: &'plan Desired,
    observed: &'plan Observation,
    requests: BTreeMap<String, NetworkCreateRequest>,
    networks: BTreeMap<&'plan str, &'plan Network>,
    volumes: BTreeMap<&'plan str, &'plan Volume>,
    containers: BTreeMap<&'plan str, &'plan Container>,
    replacements: Vec<Replacement>,
}

impl<'plan> Planner<'plan> {
    pub(super) fn new(project: &'plan Project, desired: &'plan Desired, observed: &'plan Observation) -> Self {
        let mut owners = iter::once(&project.owner).chain(desired.specs().map(|spec| &spec.owner)).flatten();
        let home = desired.home.as_deref().or_else(|| owners.next().map(|owner| owner.home.as_str()));
        let is_home = |held: &str| home == Some(held) || home.is_none() && desired.specs().next().is_none();
        let covers = |labels: Option<&HashMap<String, String>>| project.owns(labels) && project.namespace.value(labels, Label::Home).is_none_or(is_home);
        let is_external = |network: &Network| project.external_network.is_some() && network.name == project.external_network || SharedNetwork::is_joined_by(project, network);
        let networks = observed.networks.iter().filter(|network| covers(network.labels.as_ref()) || is_external(network));
        let networks = networks.filter_map(|network| Some((network.name.as_deref()?, network))).collect();
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect();
        let containers = observed.containers.iter().filter(|container| covers(container.labels()) && project.manages(container.labels()));
        let containers = containers.map(|container| (container.id.as_str(), container)).collect::<BTreeMap<_, _>>();
        let mut replacements = Replacement::read(project, observed.listed.iter().filter(|held| held.id.as_deref().is_some_and(|id| containers.contains_key(id))));
        replacements.retain(|replacement| desired.specs().any(|spec| replacement.concerns(spec)));
        Self { project, desired, observed, requests: networks::requested(project, desired.specs()), networks, volumes, containers, replacements }
    }

    pub(super) fn plan(&self) -> Result<Plan, DockerError> {
        reject_conflicts(self.conflicts()?)?;
        let begun = self.handovers(|_| false)?;
        let unsettled = self.steps(&begun)?;
        let handovers = self.handovers(|replacement| unsettled.iter().flat_map(Step::members).any(|member| replacement.concerns(&member.spec)))?;
        let changing = if handovers.len() == begun.len() { unsettled } else { self.steps(&handovers)? };
        let removing = self.orphans(&changing);
        let steps = changing.into_iter().chain(removing).collect::<Vec<_>>();
        let (occupied, leftovers) = {
            let departures = self.departures(&steps);
            let occupied = steps.iter().map(|step| self.occupants(step, &departures)).collect::<Vec<_>>();
            (occupied, self.unused_networks(&departures).chain(self.unused_volumes(&departures)?).collect::<Vec<_>>())
        };
        let steps = iter::zip(steps, occupied).map(|(step, occupied)| Step { needs: &step.needs | &occupied, ..step }).collect();
        let steps = self.ordered(deferred(steps))?.into_iter().chain(leftovers).collect();
        let provisions = self.desired.specs().flat_map(|spec| self.missing(spec)).map(|step| (step.resources.first().clone(), step)).collect::<BTreeMap<_, _>>();
        Ok(Plan { steps, provisions: provisions.into_values().collect() })
    }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let namespace = &self.project.namespace;
        let listed = self.observed.listed.iter().flat_map(|held| names(held).map(move |name| (name, held))).collect::<BTreeMap<_, _>>();
        let named = self.desired.specs().flat_map(|spec| spec.names().map(move |name| (spec, name))).filter_map(|(spec, name)| Some((spec, name, *listed.get(name.as_str())?)));
        let containers = named.map(|(spec, name, held)| {
            let (id, labels) = (held.id.as_deref(), held.labels.as_ref());
            let [stated, manager] = [spec.body.labels.as_ref(), labels].map(|labels| namespace.value(labels, Label::Manager));
            let is_apart = stated != manager || namespace.value(labels, Label::Invocation).is_some();
            let reason = spec.project(self.project).conflict(labels, id).or_else(|| is_apart.then(|| ConflictReason::Outside(id.map(str::to_owned))));
            (Resource::Container(name.clone()), reason)
        });
        let requested = self.observed.networks.iter().filter_map(|network| Some((self.requests.get(network.name.as_ref()?)?, network)));
        let networks = requested.map(|(request, network)| networks::conflict(namespace, request, network).map(|reason| (Resource::Network(request.name.clone()), reason)));
        let networks = networks.collect::<Result<Vec<_>, _>>()?;
        let stated = self.desired.specs().flat_map(|spec| volumes::stated(self.project, spec).map(move |request| (spec, request)));
        let volumes = stated.filter_map(|(spec, request)| {
            let volume = self.volumes.get(request.name.as_deref()?)?;
            let reason = spec.project(self.project).conflict(Some(&volume.labels), None).or_else(|| volumes::difference(&request, volume));
            Some((Resource::Volume(volume.name.clone()), reason))
        });
        let taken = containers.chain(networks).chain(volumes).filter_map(|(resource, reason)| Some(Conflict { resource, reason: reason? }));
        Ok(taken.unique_by(|conflict| conflict.resource.clone()).collect())
    }

    // --- [SETTLEMENTS]

    fn handovers(&self, is_superseded: impl Fn(&Replacement) -> bool) -> Result<BTreeMap<Uuid, Handover>, DockerError> {
        let settled = self.replacements.iter().filter_map(|replacement| {
            let handover = match replacement.stage {
                Stage::Begun(handover) => Ok(handover),
                Stage::Ready if self.is_sound(replacement) => Ok(Handover::Complete),
                Stage::Ready => Ok(Handover::RollBack),
                Stage::Kept if is_superseded(replacement) => self.succeeding(replacement),
                Stage::Kept => return None,
            };
            Some(handover.map(|handover| (replacement.id, handover)))
        });
        settled.collect()
    }

    fn is_sound(&self, replacement: &Replacement) -> bool {
        let is_sound = |container: &&Container| container.is_running() || container.is_completed() || container.state == State::Created;
        replacement.successors.iter().all(|record| self.containers.get(record.id.as_str()).is_some_and(is_sound))
    }

    fn succeeding(&self, replacement: &Replacement) -> Result<Handover, DockerError> {
        let serves = |records: &[Record]| records.iter().any(|record| self.desired.serving.contains(&record.id));
        let is_kept = || self.desired.specs().any(|spec| spec.keeps_predecessor && replacement.concerns(spec));
        match (serves(&replacement.successors), serves(&replacement.predecessors)) {
            (true, true) => Err(replacement.conflict(ConflictReason::Serving)),
            (true, false) => Ok(Handover::Complete),
            (false, false) if !is_kept() && self.is_sound(replacement) => Ok(Handover::Complete),
            (false, _) => Ok(Handover::RollBack),
        }
    }

    fn names(&self, handovers: &BTreeMap<Uuid, Handover>) -> BTreeMap<&str, &'plan Container> {
        let settled = self.replacements.iter().filter_map(|replacement| Some(replacement.sides(*handovers.get(&replacement.id)?)));
        let (staying, leaving): (Vec<_>, Vec<_>) = settled.unzip();
        let leaving = leaving.into_iter().flatten().map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        let current = self.containers.values().filter(|container| !leaving.contains(container.id.as_str())).map(|&container| (container.name.as_str(), container));
        let settled = staying.into_iter().flatten().filter_map(|record| Some((record.name.as_str(), *self.containers.get(record.id.as_str())?)));
        current.chain(settled).collect()
    }

    // --- [CONTAINERS]

    fn steps(&self, handovers: &BTreeMap<Uuid, Handover>) -> Result<Vec<Step>, DockerError> {
        let names = self.names(handovers);
        self.desired.containers.iter().map(|set| self.set_steps(set, &names, handovers)).flatten_ok().collect()
    }

    fn set_steps(&self, set: &NEVec<ContainerSpec>, names: &BTreeMap<&str, &Container>, handovers: &BTreeMap<Uuid, Handover>) -> Result<Vec<Step>, DockerError> {
        let mut steps = set.iter().map(|spec| self.step(spec, names)).collect::<Result<Vec<_>, _>>()?;
        let is_lasting = !set.iter().any(|spec| spec.is_temporary(&self.project.namespace));
        let first = steps.iter().position(|step| is_lasting && matches!(step.change, Change::Install(_))).unwrap_or(steps.len());
        let stays = |step: &Step| matches!(&step.change, Change::Keep { id, .. } if self.containers.get(id.as_str()).is_some_and(|container| container.state == State::Paused));
        let (paused, joining): (Vec<_>, Vec<_>) = steps.drain(first..).partition(stays);
        let ordered = steps.into_iter().chain(Step::joined(joining)).chain(paused).scan(None::<Resource>, |previous, step| {
            let concerning = self.replacements.iter().filter(|replacement| step.specs().any(|spec| replacement.concerns(spec)));
            let settling = concerning.filter_map(|replacement| {
                let settler = self.desired.specs().find(|spec| replacement.concerns(spec))?;
                Some((Resource::Container(settler.name.clone()), (replacement.id, *handovers.get(&replacement.id)?)))
            });
            let (own, others): (Vec<_>, Vec<_>) = settling.partition(|(settler, _)| step.resources.contains(settler));
            let step = Step { settles: own.into_iter().map(|(_, settled)| settled).collect(), ..step };
            let waits = (!step.is_unchanged()).then(|| previous.replace(step.resources.first().clone())).flatten();
            let needs = others.into_iter().map(|(settler, _)| settler).chain(self.requirements(&step)).chain(waits).collect();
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
        let mode = container.inspection.host_config.as_ref().and_then(|host| host.network_mode.as_ref());
        let is_foreign = |left: &&String| Some(*left) != mode && !self.networks.contains_key(left.as_str()) && self.observed.networks.iter().any(|network| network.name.as_ref() == Some(*left));
        let foreign = networks.iter().flat_map(|membership| &membership.leaves).find(is_foreign);
        Conflict::over(Resource::Container(container.name.clone()), foreign.map(|network| ConflictReason::Attached { network: network.clone() }))?;
        let must_restart = self.desired.restarting.contains(&container.id).then_some(Difference::PendingRestart);
        let (stated, held) = (Occupancy::from(&spec.body.0), Occupancy::from(container));
        let mut others = self.desired.specs().filter(|other| other.name != spec.name).map(|other| Occupancy::from(&other.body.0));
        let is_wanted = others.any(|other| other.shares_address(&held) && !other.shares_address(&stated));
        let unreserved = (is_wanted && networks.as_ref().is_none_or(|membership| membership.joins.is_empty())).then_some(Difference::NETWORKS);
        let reasons = differences.into_iter().chain([renamed, detached, unreserved, must_restart, revised].into_iter().flatten()).collect::<Vec<_>>();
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

    // --- [PROVISIONS]

    fn missing(&self, spec: &ContainerSpec) -> impl Iterator<Item = Step> {
        let image = Step::new(Resource::Image(spec.image.reference.whole()), Change::Pull(spec.image.clone()));
        let networks = spec.networks().filter_map(|(name, _)| self.requests.get(name)).filter(|request| !self.networks.contains_key(request.name.as_str()));
        let is_missing = |name: &String| !spec.existing_volumes.contains(name) && !self.volumes.contains_key(name.as_str());
        let volumes = volumes::stated(self.project, spec).filter_map(move |request| Some((request.name.clone().filter(is_missing)?, request)));
        iter::once(image)
            .chain(networks.map(|request| Step::new(Resource::Network(request.name.clone()), Change::CreateNetwork(Box::new(request.clone())))))
            .chain(volumes.map(|(name, request)| Step::new(Resource::Volume(name), Change::CreateVolume(Box::new(request)))))
    }

    fn requirements(&self, step: &Step) -> impl Iterator<Item = Resource> {
        let is_installed = matches!(step.change, Change::Install(_));
        let joins = step.membership().into_iter().flat_map(|membership| membership.joins.keys()).collect::<BTreeSet<_>>();
        let missing = step.specs().flat_map(|spec| self.missing(spec)).flat_map(|provision| provision.resources);
        missing.filter(move |resource| is_installed || matches!(resource, Resource::Network(name) if joins.contains(name)))
    }

    // --- [DEPARTURES]

    fn orphans(&self, steps: &[Step]) -> Vec<Step> {
        let namespace = &self.project.namespace;
        let declared = self.desired.specs().map(|spec| spec.name.as_str()).collect::<BTreeSet<_>>();
        let recorded = self.replacements.iter().flat_map(Replacement::records).map(|record| &record.id);
        let concerned = recorded.chain(steps.iter().flat_map(Step::subjects).filter_map(|(_, current)| current)).chain(&self.desired.serving).collect::<BTreeSet<_>>();
        let is_separate = |container: &Container| [Label::Session, Label::Manager].into_iter().any(|label| namespace.value(container.labels(), label).is_some());
        let is_left = |container: &&Container| !(self.desired.keeps_undeclared || declared.contains(container.name.as_str()) || concerned.contains(&container.id) || is_separate(container));
        let removing = self.containers.values().copied().filter(is_left).sorted_by_key(|container| &container.name).map(|container| {
            let interruption = if container.is_active() { Interruption::Service } else { Interruption::None };
            Step { interruption, ..Step::new(Resource::Container(container.name.clone()), Change::RemoveContainer(Box::new(container.clone()))) }
        });
        removing.collect()
    }

    fn departures<'step>(&'step self, steps: &'step [Step]) -> BTreeMap<&'step str, (Resource, Departure<'step>)> {
        let departing = steps.iter().flat_map(|step| {
            let is_kept = step.members().iter().any(|member| member.spec.keeps_predecessor);
            let settled = self.replacements.iter().filter_map(|replacement| Some(replacement.sides(*step.settles.get(&replacement.id)?).1)).flatten();
            let settled = settled.map(|record| (record.id.as_str(), step.resources.first(), Departure::Ends));
            let replaced = iter::zip(&step.resources, step.members())
                .filter_map(move |(resource, member)| Some((member.predecessor.as_deref()?, resource, if is_kept { Departure::StaysAside } else { Departure::Ends })));
            let changed = match &step.change {
                Change::Keep { id, .. } => step.membership().map(|membership| (id.as_str(), Departure::Leaves(&membership.leaves))),
                Change::RemoveContainer(container) => Some((container.id.as_str(), Departure::Ends)),
                Change::Install(_) | Change::Pull(_) | Change::CreateNetwork(_) | Change::CreateVolume(_) | Change::RemoveNetwork { .. } | Change::RemoveVolume(_) => None,
            };
            settled.chain(replaced).chain(changed.map(|(id, departure)| (id, step.resources.first(), departure))).collect::<Vec<_>>()
        });
        departing.map(|(id, by, departure)| (id, (by.clone(), departure))).collect()
    }

    fn occupants(&self, step: &Step, departures: &BTreeMap<&str, (Resource, Departure<'_>)>) -> BTreeSet<Resource> {
        let starts = matches!(step.change, Change::Install(_)) || step.adjustments().contains(&Adjustment::Start);
        let joins = starts || step.membership().is_some();
        let entering = step.specs().filter(|spec| joins && spec.started).map(|spec| Occupancy::from(&spec.body.0)).collect::<Vec<_>>();
        let awaited = departures.iter().filter(|(id, (by, departure))| {
            let frees_all = starts && !matches!(departure, Departure::Leaves(_));
            let leaving = self.containers.get(*id).filter(|container| !step.resources.contains(by) && container.is_active()).map(|&container| Occupancy::from(container));
            leaving.is_some_and(|leaving| entering.iter().any(|next| next.shares_address(&leaving) || frees_all && next.conflicts(&leaving)))
        });
        awaited.map(|(_, (by, _))| by.clone()).collect()
    }

    // --- [ORDER]

    fn ordered(&self, steps: Vec<Step>) -> Result<Vec<Step>, DockerError> {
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
        joined.map(|step| self.resolved(step)).collect()
    }

    fn resolved(&self, step: Step) -> Result<Step, DockerError> {
        let is_active = |records: &[Record]| records.iter().any(|record| self.containers.get(record.id.as_str()).is_some_and(|container| container.is_active()));
        let settling = self.replacements.iter().filter_map(|replacement| {
            let (staying, leaving) = replacement.sides(*step.settles.get(&replacement.id)?);
            is_active(leaving).then(|| if is_active(staying) { Interruption::Connections } else { Interruption::Service })
        });
        let interruption = settling.max().unwrap_or_default().max(step.interruption);
        let Change::Install(members) = step.change else { return Ok(Step { interruption, ..step }) };
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let members = members.into_nonempty_iter().map(|member| {
            let predecessor = member.predecessor.as_ref().and_then(|id| self.containers.get(id.as_str()).copied());
            let order = member.spec.order_after(predecessor, &member.spec.body, is_alone, keeps_predecessor)?;
            Ok(Member { order, ..member })
        });
        let members = members.collect::<Result<NEVec<_>, DockerError>>()?;
        let interruption = members.iter().map(|member| Interruption::from(member.order)).fold(interruption, Ord::max);
        Ok(Step { change: Change::Install(members), interruption, ..step })
    }

    // --- [LEFTOVERS]

    fn unused_networks(&self, departures: &BTreeMap<&str, (Resource, Departure<'_>)>) -> impl Iterator<Item = Step> {
        let is_unused = |name: &str, network: &Network| !self.desired.keeps_undeclared && !self.requests.contains_key(name) && self.project.matches(network.labels.as_ref());
        self.networks.iter().filter(move |(name, network)| is_unused(name, network)).filter_map(|(&name, network)| {
            let left_by = |(member, _): (&str, &ContainerSummary)| match departures.get(member)? {
                (by, Departure::Ends) => Some(by.clone()),
                (by, Departure::Leaves(networks)) => networks.contains(name).then(|| by.clone()),
                (_, Departure::StaysAside) => None,
            };
            let needs = self.observed.members(network).map(left_by).collect::<Option<_>>()?;
            Some(Step { needs, ..Step::new(Resource::Network(name.to_owned()), Change::RemoveNetwork { name: name.to_owned(), id: network.id.clone()? }) })
        })
    }

    fn unused_volumes(&self, departures: &BTreeMap<&str, (Resource, Departure<'_>)>) -> Result<Vec<Step>, DockerError> {
        let (observed, removed) = (self.observed, &self.desired.removed_volumes);
        let is_unread = |name: &&String| !self.volumes.contains_key(name.as_str()) && !observed.lacks_volume(name);
        removed.iter().find(is_unread).map_or(Ok(()), |name| Err(DockerError::missing(format!("volume {name}"))))?;
        let removing = removed.iter().filter_map(|name| self.volumes.get(name.as_str())).map(|&volume| {
            let resource = Resource::Volume(volume.name.clone());
            let declared = self.desired.specs().find(|spec| spec.volumes().any(|mounted| mounted == volume.name)).map(|spec| ConflictReason::User(spec.name.clone()));
            let foreign = self.project.conflict(Some(&volume.labels), None).filter(|_| !self.project.matches(Some(&volume.labels)));
            Conflict::over(resource.clone(), foreign.or(declared))?;
            let users = observed.containers.iter().filter(|container| container.volumes().any(|mounted| mounted == volume.name));
            let needs = users.map(|user| match departures.get(user.id.as_str()) {
                Some((by, Departure::Ends)) => Ok(by.clone()),
                Some((_, Departure::StaysAside | Departure::Leaves(_))) | None => Err(Conflict { resource: resource.clone(), reason: ConflictReason::User(user.name.clone()) }),
            });
            let needs = needs.collect::<Result<_, _>>()?;
            Ok::<_, Conflict>(Step { needs, ..Step::new(resource, Change::RemoveVolume(Box::new(volume.clone()))) })
        });
        let (steps, conflicts): (Vec<_>, Vec<_>) = removing.partition_result();
        reject_conflicts(conflicts).map(|()| steps)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Step {
    fn new(resource: Resource, change: Change) -> Self { Self { resources: nev![resource], change, .. } }

    fn subjects(&self) -> impl Iterator<Item = (&ContainerSpec, Option<&String>)> {
        let kept = if let Change::Keep { id, spec, .. } = &self.change { Some((&**spec, Some(id))) } else { None };
        self.members().iter().map(|member| (&member.spec, member.predecessor.as_ref())).chain(kept)
    }

    fn specs(&self) -> impl Iterator<Item = &ContainerSpec> { self.subjects().map(|(spec, _)| spec) }

    fn membership(&self) -> Option<&Membership> { self.adjustments().iter().find_map(|adjustment| if let Adjustment::Networks(membership) = adjustment { Some(membership) } else { None }) }

    fn joined(steps: Vec<Self>) -> Option<Self> {
        let resources = NEVec::try_from_vec(steps.iter().flat_map(|step| &step.resources).cloned().collect())?;
        let needs = steps.iter().flat_map(|step| &step.needs).filter(|need| resources.iter().all(|own| own != *need)).cloned().collect();
        let settles = steps.iter().flat_map(|step| step.settles.clone()).collect();
        let members = steps.into_iter().flat_map(|step| match step.change {
            Change::Install(members) => members.into(),
            Change::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency], .. }],
            Change::Pull(_) | Change::CreateNetwork(_) | Change::CreateVolume(_) | Change::RemoveContainer(_) | Change::RemoveNetwork { .. } | Change::RemoveVolume(_) => Vec::new(),
        });
        Some(Self { resources, change: Change::Install(NEVec::try_from_vec(members.collect())?), settles, needs, .. })
    }
}

fn split<T: Default>(compared: Result<T, Difference>) -> (T, Option<Difference>) { compared.map_or_else(|difference| (T::default(), Some(difference)), |change| (change, None)) }

fn deferred(steps: Vec<Step>) -> Vec<Step> {
    let arriving = steps.iter().filter(|step| step.members().iter().any(|member| member.predecessor.is_none())).map(|step| step.resources.first().clone()).collect::<BTreeSet<_>>();
    let provided = |step: &Step| step.needs.iter().filter(|need| !matches!(need, Resource::Container(_))).cloned().collect::<BTreeSet<_>>();
    let awaited = |removal: &Step| steps.iter().filter(|step| removal.provides(&step.needs)).map(provided).reduce(|one, other| &one | &other).unwrap_or_else(|| arriving.clone());
    let needs = steps.iter().map(|step| if step.is_removal() { awaited(step) } else { step.needs.clone() }).collect::<Vec<_>>();
    iter::zip(steps, needs).map(|(step, needs)| Step { needs, ..step }).collect()
}
