use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{DeviceRequest, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, Segment};
use zirbana_compute::offers::Offering;
use zirbana_docker::Docker;
use zirbana_docker::projects::plan::Policy;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::Unmet;
use zirbana_placement::selection::Change;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_rollouts::autoscaling::Desired;
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use super::rollback;
use crate::accounts::Secrets;
use crate::application::configuration::{self, Connected, Surroundings};
use crate::application::container::DockerRuntime;
use crate::application::copies::{self, Waiting};
use crate::application::image::Runnable;
use crate::application::launching;
use crate::application::pods::{self, PodRuntime};
use crate::application::runtime::{Platform, Runtime, Supply, Unprepared, Version};
use crate::definition::target;
use crate::definition::values::Values;
use crate::errors::refused;
use crate::grants::Grants;
use crate::host::Run;
use crate::host::ownership::{Component, has_same_owner};
use crate::machines::hosts::{self, Engine, Facts, Provision, Reached};
use crate::machines::{registries, servers};
use crate::network::connectivity::Connectivity;
use crate::network::meshes::DeclaredMesh;
use crate::operator::Operator;
use crate::plan::inventory::{self, Inventory, demand, each, gpu_workloads};
use crate::state::availability::Availability;
use crate::state::release::ReleaseVersion;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Selection<'run> {
    Apps(&'run BTreeSet<Address>),
    Machine(&'run Machine),
    Counts { desired: &'run BTreeMap<ProcessReference, Desired>, offers: &'run BTreeMap<Id<{ Kind::MachinePool }>, Offering> },
}

impl<'run> Selection<'run> {
    const fn offers(self) -> Option<&'run BTreeMap<Id<{ Kind::MachinePool }>, Offering>> {
        match self {
            Self::Counts { offers, .. } => Some(offers),
            Self::Apps(_) | Self::Machine(_) => None,
        }
    }

    fn moving(self, intent: &Intent, state: &Snapshot) -> BTreeMap<ProcessReference, Desired> {
        match self {
            Self::Apps(_) => BTreeMap::new(),
            Self::Machine(machine) => movable(intent, state, machine),
            Self::Counts { desired, .. } => desired.clone(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Host<'run> {
    Machine { machine: &'run Id<{ Kind::Machine }>, connection: &'run Client, docker: &'run Docker },
    Cluster(&'run Id<{ Kind::Cluster }>),
}

struct Seen {
    connection: Client,
    engine: Engine,
    policy: Policy,
    devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
}

pub(super) struct Edition {
    pub document: Document,
    pub placement: Placement,
}

impl Edition {
    pub(super) async fn compose(run: &Run, operator: &Operator<'_>, state: &Snapshot, standing: Evidence, (app, release): (&Id<{ Kind::App }>, &ReleaseVersion<'_>)) -> Result<Self, DeploymentError> {
        let name = operator.name();
        let document = rollback::serving(operator.document, &name, state, Some((app, release)))?;
        let environment = target::environment(&document, &name)?;
        let intent = target::placement(&document, environment, &state.native())?;
        let placement = demand::settled(&intent, environment, Change { chosen: Some(NEBTreeSet::new(app.into())), .. }, standing, run.deadline()).await?;
        Ok(Self { document, placement })
    }
}

pub(crate) struct Standing<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    pub processes: BTreeSet<ProcessReference>,
    pub moves: BTreeMap<ProcessReference, (Desired, Assignment)>,
    pub unmet: BTreeMap<Address, Unmet>,
    placement: Placement,
    evidence: Evidence,
    inventory: Inventory,
    machines: BTreeMap<ComputeTarget, Result<Seen, Arc<DeploymentError>>>,
    releases: BTreeMap<Id<{ Kind::App }>, Uuid>,
    sources: OnceCell<(Secrets, Grants)>,
}

impl<'run> Standing<'run> {
    pub(crate) async fn during<T>(
        run: &Run,
        operator: &Operator<'_>,
        state: &Snapshot,
        selection: Selection<'_>,
        work: impl AsyncFnOnce(&Operator<'_>, &Standing<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let name = operator.name();
        let document = rollback::serving(operator.document, &name, state, None)?;
        let operator = Operator::connecting(run, &document, Some(target::environment(&document, &name)?), operator.host);
        let standing = Box::pin(Standing::open(run, &operator, state, selection)).await?;
        work(&operator, &standing).await
    }

    async fn open(run: &'run Run, operator: &'run Operator<'run>, state: &Snapshot, selection: Selection<'_>) -> Result<Self, DeploymentError> {
        let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: operator.name() })?;
        let intent = target::placement(operator.document, environment, &state.native())?;
        let serving = environment.machines.iter().filter(|machine| state.availability(machine).retains_work());
        let seen =
            run.bounded(async || Ok::<_, DeploymentError>(each(serving, run.parallel, async |machine| (machine, Box::pin(look(operator, environment, &intent, machine, state)).await)).await)).await?;
        let (facts, machines): (Vec<_>, BTreeMap<_, _>) = seen
            .into_iter()
            .map(|(machine, seen)| {
                let (host, seen) = seen.map_or_else(|error| (None, Err(Arc::new(error))), |(facts, seen)| (Some(facts), Ok(seen)));
                let provision = host.is_none().then_some(Provision::Start);
                ((machine.id.name().clone(), inventory::Machine { provision, host, ..inventory::Machine::default() }), (ComputeTarget::from(machine.id.clone()), seen))
            })
            .unzip();
        let unseen = environment.machines.iter().filter(|machine| !state.availability(machine).retains_work()).map(|machine| {
            let observed = machine.pool.as_ref().zip(selection.offers()).and_then(|(pool, offers)| offers.get(pool)).cloned();
            let provision = if state.availability(machine) == Availability::Absent { Provision::Allocate } else { Provision::Start };
            (machine.id.name().clone(), inventory::Machine { observed, provision: Some(provision), ..inventory::Machine::default() })
        });
        let mut inventory = Inventory::default();
        inventory.mesh = operator.document.mesh(environment).map(|mesh| DeclaredMesh::new((&operator.project, mesh, environment), state, [], |_| false)).transpose()?;
        inventory.machines.extend(facts.into_iter().chain(unseen));
        let choosing = |chosen: BTreeSet<Address>| Change { chosen: NEBTreeSet::try_from_set(chosen.into_iter().filter(|address| intent.dependencies.declares(address)).collect()), .. };

        let moving = selection.moving(&intent, state);
        let solved = OptionFuture::from((!moving.is_empty()).then(async || {
            let standing = demand::standing(operator, environment, (&inventory, state));
            let mut evidence = demand::moving(environment, (&inventory, state), &moving, standing);
            let supported = each(moving.keys().map(|process| &process.app).unique(), run.parallel, async |app| (app, architectures((run, operator), &inventory, state, app).await)).await;
            let supported = supported.into_iter().filter(|(_, known)| !known.is_empty()).collect_vec();
            for (name, limits) in &mut evidence.machines {
                let open = environment.machines.iter().find(|machine| machine.id.name() == name && state.availability(machine).accepts_work()).map(|machine| ComputeTarget::from(machine.id.clone()));
                let unprepared = moving.keys().filter(|process| open.as_ref().is_some_and(|on| copies::is_unprepared(state, process, on))).map(Address::from);
                let unsupported = supported.iter().filter(|(_, known)| inventory.machines.get(name).is_some_and(|machine| !machine.runs(known))).map(|(app, _)| Address::from(*app));
                limits.incompatible.extend(unprepared.chain(unsupported));
            }
            let schedule = intent.schedule(environment, choosing(moving.keys().map(Address::from).collect()), evidence);
            match demand::solved(schedule, run.deadline()).await {
                Err(error) => match error.find() {
                    Some(PlanError::Conflicts(conflicts)) => Ok::<_, DeploymentError>((BTreeMap::new(), moving.iter().map(|moving| unplaced(state, moving, conflicts)).collect::<BTreeMap<_, _>>())),
                    _ => Err(error),
                },
                Ok(placement) => {
                    let refused = moving.iter().filter_map(|moving| Some(unplaced(state, moving, placement.refused.get(&Address::from(moving.0))?)));
                    Ok((moves(state, &moving, &placement), refused.chain(placement.unmet.clone()).collect()))
                }
            }
        }));
        let (moves, unmet) = solved.await.transpose()?.unwrap_or_default();
        let placed = (!moves.is_empty()).then(|| {
            let mut placed = state.clone();
            for (process, (desired, assignment)) in &moves {
                let replicas = placed.replicas.get_mut(&Address::from(process));
                replicas.into_iter().for_each(|replicas| (replicas.desired, replicas.places) = (*desired, places(assignment)));
            }
            placed
        });

        let apps = match selection {
            Selection::Apps(apps) => apps.clone(),
            Selection::Machine(_) | Selection::Counts { .. } => moving.keys().map(|process| Address::from(&process.app)).collect(),
        };
        let evidence = demand::standing(operator, environment, (&inventory, placed.as_ref().unwrap_or(state)));
        let placement = demand::settled(&intent, environment, choosing(apps), evidence.clone(), run.deadline()).await?;
        inventory.machines.retain(|name, _| machines.keys().any(|on| on.try_as_machine_ref().is_some_and(|on| on.name() == name)));
        let releases = state.apps().filter_map(|(app, _)| {
            let (_, versions) = state.versions(&app);
            Some((app, versions.candidate.or(versions.stable)?.release))
        });
        let processes = moving.into_keys().collect();
        Ok(Self { run, operator, environment, processes, moves, unmet, placement, evidence, inventory, machines, releases: releases.collect(), sources: OnceCell::new() })
    }

    // --- [MACHINES]

    pub(super) fn engines(&self) -> Vec<(Name, Docker)> {
        let seen = self.machines.iter().filter_map(|(on, seen)| Some((on.try_as_machine_ref()?.name().clone(), seen.as_ref().ok()?.engine.docker.clone())));
        seen.collect()
    }

    fn seen(&self, on: &ComputeTarget) -> Result<(&Id<{ Kind::Machine }>, &Seen), DeploymentError> {
        let (machine, seen) = self.machines.get_key_value(on).ok_or_else(|| refused(&on.into(), "is not in service"))?;
        let machine = machine.try_as_machine_ref().ok_or_else(|| refused(&on.into(), "is no machine"))?;
        seen.as_ref().map(|seen| (machine, seen)).map_err(|error| Arc::clone(error).into())
    }

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> {
        let reached = |machine: &Machine| Some(self.machines.get(&machine.id.clone().into())?.as_ref().ok()?.connection.host().to_owned());
        let addresses = self.environment.machines.iter().filter_map(|machine| Some((machine.id.clone(), reached(machine).or_else(|| Reached::host(machine, None))?)));
        addresses.collect()
    }

    // --- [CONTAINERS]

    pub(crate) async fn end_unrecorded(&self, state: &Snapshot, on: &ComputeTarget) -> Result<Option<Waiting>, DeploymentError> {
        let unrecorded = self.unrecorded(state, on);
        if unrecorded.is_empty() {
            return Ok(None);
        }
        let scope = Scope::write(unrecorded.keys().map(|process| Address::from(process).operation()));
        let ending = self.operator.claimed(self.run, scope, format!("end copies on {on} that nothing records"), async |claim| {
            let (runtime, state) = (self.runtime(on, claim).await?, claim.state());
            let containers = self.unrecorded(&state, on).into_iter().filter(|(process, _)| unrecorded.contains_key(process)).flat_map(|(_, containers)| containers);
            let ended = containers.map(async |container| {
                runtime.stop(container).await?;
                runtime.discard(container).await
            });
            DeploymentError::all(join_all(ended).await.into_iter().filter_map(Result::err))
        });
        match ending.await {
            Ok(()) => Ok(None),
            Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => Ok(Some(Waiting::Claimed(holder))),
            Err(error @ DeploymentError::Store(_)) => Err(error),
            Err(error) => Ok(Some(Waiting::Running(error))),
        }
    }

    fn unrecorded(&self, state: &Snapshot, on: &ComputeTarget) -> BTreeMap<ProcessReference, Vec<&str>> {
        let project = &self.operator.project;
        let observed = self.machines.get(on).into_iter().flatten().flat_map(|seen| &seen.engine.observed.containers);
        let owned = observed.filter(|container| project.owns(container.labels()) && has_same_owner(container.labels(), Some(&project.labels())));
        let copies = owned.filter_map(|container| match Component::read(container.labels())? {
            Component::Process { process, replica: Some(_) } => Some((process, container)),
            Component::Process { replica: None, .. } | Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
        });
        let unrecorded = copies.filter(|(process, container)| state.lacks_copy(process, on, |known, member| known == container.name || member.id.as_ref() == Some(&container.id)));
        grouped(unrecorded.map(|(process, container)| (process, [container.id.as_str()])))
    }

    // --- [RELEASES]

    async fn edition(&self, state: &Snapshot, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> Result<Option<Edition>, DeploymentError> {
        let composing = (self.releases.get(app) != Some(&release.release)).then(|| Edition::compose(self.run, self.operator, state, self.evidence.clone(), (app, release)));
        OptionFuture::from(composing).await.transpose()
    }

    async fn sources(&self, state: &Snapshot) -> Result<&(Secrets, Grants), DeploymentError> {
        let reading = self.sources.get_or_try_init(async || {
            let granted = async {
                let grants = Grants::read(self.operator, Some(state)).await;
                grants.located(&self.connectivity(state)).announced(state).await
            };
            let (secrets, grants) = tokio::join!(Secrets::application(self.operator.document, Some(self.environment), self.operator.host), granted);
            Ok::<_, DeploymentError>((secrets?, grants))
        });
        reading.await
    }
}

impl Platform for Standing<'_> {
    fn placement(&self) -> &Placement { &self.placement }

    fn evidence(&self) -> Evidence { self.evidence.clone() }

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Connectivity<'held> {
        Connectivity::new((self.operator.document, self.environment, &self.operator.project), (&self.placement, state, &self.inventory), |_| None)
    }

    fn running(&self, on: &ComputeTarget) -> Option<BTreeSet<&str>> {
        let seen = self.machines.get(on)?.as_ref().ok()?;
        Some(seen.engine.observed.containers.iter().filter(|container| container.is_running()).map(|container| container.id.as_str()).collect())
    }

    fn booted(&self, on: &ComputeTarget) -> Option<Timestamp> {
        let (seen, host) = (self.machines.get(on)?.as_ref().ok()?, self.inventory.machines.get(on.try_as_machine_ref()?.name())?.host.as_ref()?);
        host.booted(seen.engine.observed.time)
    }

    async fn runtime<'held>(&'held self, on: &ComputeTarget, claim: &'held Claim) -> Result<Runtime<'held>, DeploymentError> {
        if let ComputeTarget::Cluster(cluster) = on {
            let state = claim.state();
            return Ok(Runtime::Cluster(PodRuntime::open(self.operator, self.environment, cluster, claim, &self.connectivity(&state)).await?));
        }
        let (machine, Seen { engine: Engine { docker, daemon, observed }, policy, devices, .. }) = self.seen(on)?;
        Ok(Runtime::Machine(DockerRuntime {
            docker: claim.fenced(docker.clone()),
            daemon,
            project: &self.operator.project,
            observed,
            policy,
            claim,
            environment: Some(self.environment),
            machine: Some(machine),
            devices: Some(devices),
            addresses: self.connectivity(&claim.state()).addresses(machine),
            declared: BTreeSet::new(),
            restart: RestartPolicyNameEnum::UNLESS_STOPPED,
            bound: self.run.parallel,
        }))
    }

    async fn supply<T>(
        &self,
        state: &Snapshot,
        (reference, release, on): (&ProcessReference, &ReleaseVersion<'_>, &ComputeTarget),
        work: impl AsyncFnOnce(Supply<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let edition = self.edition(state, &reference.app, release).await?;
        let (document, environment, placement) = match &edition {
            Some(Edition { document, placement }) => (document, target::environment(document, self.environment.id.name())?, placement),
            None => (self.operator.document, self.environment, &self.placement),
        };
        let (host, image) = match on {
            ComputeTarget::Cluster(cluster) => (Host::Cluster(cluster), pods::acquired(&*self.operator.registry()?, release, on).await?),
            ComputeTarget::Machine(_) => {
                let (machine, Seen { connection, engine: Engine { docker, daemon, .. }, .. }) = self.seen(on)?;
                (Host::Machine { machine, connection, docker }, Runnable::released((docker, &daemon.platform), &self.operator.project, release, on).await?)
            }
        };
        let image = image.ok_or_else(|| unprepared(on, Address::from(&reference.app).child(Segment::Artifacts)))?;

        let (secrets, grants) = self.sources(state).await?;
        let values = Values { document, environment: Some(environment), secrets: &secrets.names };
        let connectivity = Connectivity::new((document, environment, &self.operator.project), (placement, state, &self.inventory), |_| None);
        let surroundings = Surroundings { values, connectivity: &connectivity, grants, addresses: self.addresses() };
        supply(&surroundings, host, (reference, release.release), &image, work).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VERSIONS]

pub(super) async fn supply<T>(
    surroundings: &Surroundings<'_>,
    host: Host<'_>,
    (reference, release): (&ProcessReference, Uuid),
    image: &Runnable,
    work: impl AsyncFnOnce(Supply<'_>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let (values, Connectivity { placement, state, .. }) = (surroundings.values, surroundings.connectivity);
    let undeclared = || DeploymentError::Unplanned { name: reference.process.clone() };
    let (app, environment) = values.document.app(reference.app.name()).zip(values.environment).ok_or_else(undeclared)?;
    let process = environment.sized(reference, app.process(&reference.process).ok_or_else(undeclared)?);
    let named = (&reference.process, &process);
    let program = values.process(app, named);
    let used = app.resources.keys().map(|key| (app, key)).chain(program.connections());
    let read = |connected: &Connected<'_>| configuration::released(values, app, named, release, connected);
    let (on, configured) = match host {
        Host::Machine { machine, connection, docker } => (ComputeTarget::from(machine.clone()), surroundings.connect((machine, connection, docker), program.owner(), used, None, read).await),
        Host::Cluster(cluster) => (ComputeTarget::from(cluster.clone()), surroundings.connect_pods(cluster, program.owner(), used, read).await),
    };
    let (configuration, paths) = configured.map_err(|error| match &error {
        DeploymentError::Unsupplied(needs) if let Some(Producer::Declared(missing)) = needs.keys().next() => unprepared(&on, missing.clone()),
        _ => error,
    })?;
    let routes = placement.routes_to(&reference.into()).collect_vec();
    let version = Version { app, name: &reference.process, process: &process, image, configuration: &configuration, published: None, routes: &routes };
    work(Supply { version, paths, credentials: state.app_generations(values, app, &placement.resources.instances) }).await
}

pub(super) fn unprepared(on: &ComputeTarget, missing: Address) -> DeploymentError { DeploymentError::foreign(FailureClass::Refused, Unprepared { on: on.clone(), missing }) }

// --- [IMAGES]

async fn architectures((run, operator): (&Run, &Operator<'_>), inventory: &Inventory, state: &Snapshot, app: &Id<{ Kind::App }>) -> Vec<Arch> {
    let (_, versions) = state.versions(app);
    let Some(ReleaseVersion { contents, images, .. }) = versions.candidate.or(versions.stable) else { return Vec::new() };
    let holders = images.keys().filter_map(|on| inventory.machines.get(on.try_as_machine_ref()?.name())?.host.as_ref());
    let held = holders.map(|host| host.machine.architecture.clone()).collect::<Vec<_>>();
    if inventory.machines.values().all(|machine| machine.runs(&held)) {
        return held;
    }
    let resolving = run.bounded(async || {
        let registry = operator.registry()?;
        let published = contents.registry_images(images.values().unique()).map(async |reference| Ok::<_, DeploymentError>(registry.resolve(&reference).await?.architectures()));
        DeploymentError::collected(join_all(published).await)
    });
    let published = resolving.await.inspect_err(|error| tracing::warn!(%app, %error, "the registry does not say on which architectures the image runs, so copies go to those that have it"));
    held.into_iter().chain(published.unwrap_or_default().into_iter().flatten()).collect()
}

// --- [PLACES]

fn movable(intent: &Intent, state: &Snapshot, machine: &Machine) -> BTreeMap<ProcessReference, Desired> {
    let (on, takes_work_again) = (ComputeTarget::from(machine.id.clone()), state.takes_work_again(&machine.id));
    let may_run = |process: &ProcessReference| intent.processes.iter().any(|run| run.process == *process && run.on.machines().any(|candidate| *candidate == machine.id));
    let recorded = state.replicas.iter().filter_map(|(process, replicas)| Some((ProcessReference::try_from(process).ok()?, replicas)));
    recorded.filter(|(process, replicas)| replicas.stands_on(&on) || takes_work_again && may_run(process)).map(|(process, replicas)| (process, replicas.desired)).collect()
}

fn moves(state: &Snapshot, moving: &BTreeMap<ProcessReference, Desired>, solved: &Placement) -> BTreeMap<ProcessReference, (Desired, Assignment)> {
    let moves = moving.iter().filter_map(|(process, desired)| {
        let address = Address::from(process);
        let replicas = state.replicas.get(&address).filter(|_| !solved.refused.contains_key(&address))?;
        let assignment = &solved.processes.iter().find(|run| run.process == *process)?.on;
        let desired = Desired { copies: solved.unmet.get(&address).map_or_else(|| assignment.copies(), |unmet| unmet.desired), ..*desired };
        (places(assignment) != replicas.places || desired.copies != replicas.desired.copies).then(|| (process.clone(), (desired, assignment.clone())))
    });
    moves.collect()
}

fn unplaced(state: &Snapshot, (process, desired): (&ProcessReference, &Desired), conflicts: &NEVec<PlacementConflict>) -> (Address, Unmet) {
    let address = Address::from(process);
    let placed = state.replicas.get(&address).map_or(0, |replicas| replicas.places.values().sum());
    (address, Unmet { desired: desired.copies, placed, limits: conflicts.iter().cloned().collect() })
}

fn places(assignment: &Assignment) -> BTreeMap<ComputeTarget, usize> { assignment.targets().map(|(on, copies)| (on, copies.get())).collect() }

// --- [MACHINES]

async fn look(operator: &Operator<'_>, environment: &Environment, intent: &Intent, machine: &Machine, state: &Snapshot) -> Result<(Facts, Seen), DeploymentError> {
    let connection = operator.connections(environment).client(machine, state).await?;
    let workloads = gpu_workloads(&operator.project, intent, &machine.id);
    let (facts, engine) = Box::pin(hosts::observe(&connection, Some((&operator.project, &workloads, &registries(operator.document))), operator.parallel)).await?;
    let Engine { docker, daemon, observed } = engine.ok_or_else(|| servers::unsupported(machine, "its Docker does not answer"))?;
    let devices = facts.accelerators().map(|accelerators| workloads.claim(machine.id.name(), &accelerators.inventory)).transpose()?.unwrap_or_default();
    let policy = launching(&observed, BTreeSet::new());
    Ok((facts, Seen { connection, engine: Engine { docker: docker.with_registry(operator.registry()?), daemon, observed }, policy, devices }))
}
