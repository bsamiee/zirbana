use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use zirbana::app::process::Once;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Hosting;
use zirbana_state::bucket::StateKey;
use zirbana_state::environment::{Claim, ClaimStore, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget, ReleaseSource};
use zirbana_state::unit::Revision;

use crate::accounts::credentials::ROOT_KEY;
use crate::accounts::{Accounts, Secrets};
use crate::application::{Runtime, seeds};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, store};
use crate::machines::connections::Connections;
use crate::network::Topology;
use crate::plan::{Deployment, Opening};
use crate::release::{Release, app_failure};
use crate::report::Plan;
use crate::rollout::{Applied, MachineApplied, Promotion, PublishedService};
use crate::services::{SchemaInputs, Services};
use crate::{DeploymentError, machines};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) async fn environment_store(document: &Document, host: &Host, held: &Secrets) -> Result<ClaimStore, DeploymentError> {
    let backend = &document.backend;
    match &document.state {
        None => Ok(ClaimStore::File { store: EngineHome::User(&host.home).path(Location::Directory(Directory::Store)), backend: backend.clone() }),
        Some(bucket) => {
            let root = held
                .names
                .get(ROOT_KEY)
                .and_then(|value| value.expose_secret().trim().parse::<StateKey>().ok())
                .ok_or_else(|| DeploymentError::Unsupported { target: backend.clone(), reason: format!("{ROOT_KEY} must contain an age identity to open the state bucket") })?;
            Ok(ClaimStore::Bucket { store: store(backend, bucket, &held.names).await?, root: Arc::new(root) })
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn access<'machine>(
    document: &Document,
    named: &Environment,
    host: &Host,
    held: &Secrets,
    accounts: &Accounts,
    machines: impl IntoIterator<Item = &'machine Machine>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<Name, Result<server::Access, DeploymentError>>, Snapshot), DeploymentError> {
    let machines = machines.into_iter().filter(|machine| machine.uses_ssh());
    let storage = environment_store(document, host, held).await?;
    let state = storage.read(named.id.name()).await?;
    let project = crate::ownership::project(&document.backend, named.id.name());
    let connections = Connections::new(&project, named, accounts, &held.names);
    let reached = stream::iter(machines)
        .map(async |machine| {
            let opened = server::observe(&connections, machine, &state).await;
            (machine.id.name().clone(), opened)
        })
        .buffer_unordered(bound.get())
        .collect()
        .await;
    Ok((reached, state))
}

pub(crate) async fn admit_operators(run: &mut Run, plan: &Plan, opening: &Opening<'_>, promotion: Option<Promotion>) -> Result<Option<Promotion>, DeploymentError> {
    let Opening { document, named, host, held, native, basis, .. } = opening;
    let storage = run.bounded(async || environment_store(document, host, held).await).await?;
    let mut claim = storage.open(named.id.name(), &host.claimant(format_args!("apply {}", named.id.name()))?).await?;
    let deadline = run.readiness_deadline(document.timeout);
    let accounts = Accounts::new(&held.names, *native);
    let topology = Topology { backend: &document.backend, environment: named, accounts: &accounts };
    let result = run
        .bounded(async || {
            claim.require_basis(*basis).await?;
            let networks = plan.inventory().map(|evidence| &evidence.connectivity).into_iter().flatten();
            Box::pin(topology.admit_operators(networks, Revision::new(host.started), &mut claim, deadline)).await?;
            Ok(claim.state().basis()?)
        })
        .await;
    let current = crate::host::released(claim, result).await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.map(|expected| if expected == *basis { current } else { expected }), ..promotion }))
}

pub(crate) async fn apply(run: &mut Run, plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let Deployment { document, named, host, bound, basis, held, placement, native, machines, images, input, schemas } = deployment;
    let target = named.id.name();
    let holder = host.claimant(format_args!("apply {target}"))?;
    let storage = run.bounded(async || environment_store(document, host, &held).await).await?;
    let mut claim = storage.open(target, &holder).await?;
    let authenticated = Host { auth_config: held.docker_auth_config, ..host.clone() };
    let project = crate::ownership::project(&document.backend, target);
    let mut work = machines::Work {
        project: &project,
        document,
        environment: named,
        host: &authenticated,
        runs: &placement.processes,
        images: &images,
        bound,
        deadline: run.readiness_deadline(document.timeout),
        secrets: &held.names,
        native,
        unsettled: BTreeMap::new(),
    };
    let result = run
        .bounded(async || {
            if let Some(expected) = promotion.and_then(|promotion| promotion.expected)
                && expected != basis
            {
                return Err(StateFailure::Stale { expected, actual: basis }.into());
            }
            claim.require_basis(basis).await?;
            let source = promotion.map(|promotion| promotion.source);
            let (release, machines, failures) = Box::pin(deploy(&mut work, &plan, &placement, machines, (input, schemas), source, &mut claim)).await?;
            Ok(Applied { plan, release: Some(release), machines, failures })
        })
        .await;
    recover(&mut work).await;
    crate::host::released(claim, result).await
}

async fn deploy(
    work: &mut machines::Work<'_>,
    plan: &Plan,
    placement: &zirbana_placement::placement::Placement,
    mut machines: BTreeMap<Name, zirbana_ssh::Client>,
    (input, captured): (Option<crate::application::image::BuildInput>, SchemaInputs),
    source: Option<ReleaseSource>,
    claim: &mut Claim<'_>,
) -> Result<(zirbana_state::environment::DeploymentIdentity, BTreeMap<Name, MachineApplied>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let (document, named, bound) = (work.document, work.environment, work.bound);
    let target = named.id.name();
    let Resources { instances, containers, daemons } = &placement.resources;
    let applications = placement.applications(document).map_err(|error| DeploymentError::Unsupported { target: target.clone(), reason: error.to_string() })?;
    machines::daemons::dependencies(target, daemons)?;
    let mut targets = named.machines.iter().map(|machine| (machine.id.name(), machines::Target::default())).collect::<BTreeMap<_, _>>();
    for instance in instances {
        let Hosting::Machine { member, on } = &instance.placed.form else { continue };
        if let Some(prior) = claim.state().volumes.get(instance.name())
            && prior != on.name()
        {
            return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name()) });
        }
        let assigned = targets.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        assigned.instances.push(zirbana_placement::services::Instance { placed: *member, ..instance.clone() });
    }
    for container in containers {
        let assigned = targets.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        assigned.containers.push(zirbana::container::Container { on: (), ..container.clone() });
    }
    let project = work.project;
    let (mut reviewed, mut failures): (BTreeMap<_, _>, Vec<_>) = targets.iter().partition_map(|(&id, assigned)| {
        let prepared = || Ok::<_, DeploymentError>((crate::worker::routes(&assigned.instances, id)?, Services::resolve_captured(project, &assigned.instances, &named.postgres, bound, &captured)?));
        match prepared() {
            Ok(services) => itertools::Either::Left((id, services)),
            Err(error) => itertools::Either::Right((id.clone(), error)),
        }
    });
    let schemas = captured.digests().collect::<Vec<_>>();
    let scheduled = work.runs.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let apps = document.apps.iter().filter(|app| scheduled.contains(&app.id)).collect::<Vec<_>>();
    let processes = work.runs.iter().map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
    let services = instances.iter().filter_map(|instance| if let Hosting::Machine { on, .. } = &instance.placed.form { Some((instance.name(), on)) } else { None }).collect::<Vec<_>>();
    let digests = work.images.iter().map(|(reference, image)| (reference.to_string(), image.digest.to_string())).collect::<BTreeMap<_, _>>();
    let declared = (&document.schema, &document.backend, &document.forms, &document.network, &document.telemetry, apps, named);
    let intent = (declared, processes, &services, &placement.ingress, source, &schemas, digests);
    let (mut release, operation) = claim
        .update(|state| {
            let release = Release::new((document, named), work.host, work.runs, &intent, work.secrets, state, input)?;
            state.record = core::mem::take(&mut state.record).place(targets.values().flat_map(|machine| &machine.instances).map(crate::services::state_placement))?;
            let operation = state.begin_release(release.identity.clone(), OperationAction::Apply, source.map(NativeReceipt::ReleaseSource), Timestamp::now())?;
            Ok::<_, DeploymentError>((release, operation))
        })
        .await?;
    let revision = release.identity.revision;
    let accounts = Accounts::new(work.secrets, work.native);
    Box::pin(crate::storage::prepare(named, &accounts, plan.assets(), revision, claim, (bound, work.deadline))).await?;
    let planned_networks = plan.inventory().map(|evidence| &evidence.connectivity).ok_or_else(|| DeploymentError::Unplaced { environment: target.clone() })?;
    let topology = Topology { backend: &document.backend, environment: named, accounts: &accounts };
    let (attachments, peerings) = topology.prepare(planned_networks, revision, claim, (bound, work.deadline)).await?;
    failures.extend(Box::pin(server::provision(work, plan, &attachments, &mut machines, claim)).await?);
    if let Err(error) = Box::pin(topology.reconcile_routes(planned_networks, &attachments, &machines, (revision, work.deadline), claim)).await {
        failed(target, error, &mut failures)?;
    }
    let mut engines = BTreeMap::new();
    for machine in &named.machines {
        let id = &machine.id;
        let Some(connection) = machines.remove(id.name()) else { continue };
        let active = release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply);
        claim.intend(&active, Timestamp::now(), Some(id.clone())).await?;
        let reached = async {
            let ready = server::initialized(machine, connection, claim, work.deadline).await?;
            machines::engine(ready).await
        }
        .await;
        match reached {
            Ok(engine) => {
                engines.insert(id.name().clone(), engine);
            }
            Err(error) => failed(id.name(), error, &mut failures)?,
        }
    }
    let machines::Admission { mut devices, interfaces, routes, failures: inadmissible } = work.admit(placement, &engines).await;
    for (id, error) in inadmissible {
        engines.remove(&id);
        failures.push((id, error));
    }
    let paths = crate::network::connectivity::Paths { environment: named, placement, routes: &routes, interfaces: &interfaces, attachments: &attachments, peerings: &peerings };
    let origins = match crate::ingress::origins(&paths) {
        Ok(origins) => origins,
        Err(error) => {
            failed(target, error, &mut failures)?;
            BTreeMap::new()
        }
    };
    let private = crate::network::connectivity::Connectivity::observe(document, &paths);
    let (hosted, service_failures) = crate::hosted::reconcile(&document.backend, named, instances, &accounts, revision, claim, (bound, work.deadline)).await?;
    failures.extend(service_failures);
    let routed_containers = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            zirbana::route::Target::Container(id) => Some(id.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let retained_backends = crate::ingress::retained_backends(claim.state())?;
    let container_scope = |machine: &Name| crate::ingress::ContainerScope { origin: origins.get(machine).copied(), routed: &routed_containers, retained: retained_backends.get(machine) };
    failures.extend(release.acquire(work.host, work.runs, &engines, work.images, bound, claim).await?);
    let mut prepared = BTreeMap::new();
    let mut ready = BTreeMap::new();
    for machine in &named.machines {
        let id = &machine.id;
        let (Some(engine), Some((workers, requirements)), Some(destination)) = (engines.get(id.name()), reviewed.remove(id.name()), targets.get(id.name())) else { continue };
        let result = async {
            let allocation = machines::Allocation {
                ingress: container_scope(id.name()),
                private: private.publications(id),
                devices: devices.remove(id.name()).unwrap_or_default(),
                revision,
                hosted: placement.runs_on(id).map(|(run, _)| run.process.app.clone()).collect(),
            };
            let has_apps = !allocation.hosted.is_empty();
            let archived = crate::continuity::schedule::required(named, &destination.instances);
            for scope in destination.engine_scopes(id, daemons, !workers.is_empty() || archived.is_some()) {
                machines::bootstrap::install_remote(&engine.0.clone().into(), id.name(), &work.host.engine, scope).await?;
            }
            let outcome = Box::pin(destination.prepare((id, engine.clone()), requirements, work, allocation, claim)).await?;
            if !outcome.failures.is_empty() {
                outcome.failures.into_iter().try_for_each(|error| failed(id.name(), error, &mut failures))?;
                return Ok(None);
            }
            outcome.docker.recover_replacements(project).await?;
            if has_apps {
                crate::application::ready_bridge(&outcome.docker, project).await?;
            }
            let mover = workers.daemon(id, &claim.state().record, &work.host.engine.version)?;
            let desired = daemons.iter().cloned().chain(mover).collect::<Vec<_>>();
            Box::pin(machines::daemons::reconcile(&outcome.connection, project, target, id, &desired, bound)).await?;
            crate::continuity::schedule::schedule((&outcome.connection, id.name()), (&document.backend, target), archived, &claim.state().record, work.secrets).await?;
            let services = destination
                .instances
                .iter()
                .flat_map(|instance| {
                    claim.state().record.instances.get(instance.name()).into_iter().flat_map(move |record| {
                        record.ports.iter().map(move |(&port, published)| PublishedService {
                            instance: instance.name().clone(),
                            port,
                            endpoint: SocketAddr::from((Ipv4Addr::LOCALHOST, published.get())),
                        })
                    })
                })
                .collect();
            let report = MachineApplied { host: outcome.connection.host().to_owned(), services, processes: Vec::new() };
            Ok(Some((outcome, report)))
        }
        .await;
        match result {
            Ok(Some((outcome, report))) => {
                prepared.insert(id.name().clone(), outcome);
                ready.insert(id.name().clone(), report);
            }
            Ok(None) => (),
            Err(error) => {
                if let Some(docker) = work.unsettled.get(id.name()).cloned()
                    && recover_machine(project, id.name(), docker).await
                {
                    work.unsettled.remove(id.name());
                }
                failed(id.name(), error, &mut failures)?;
            }
        }
    }
    let connected = prepared.keys().cloned().collect::<BTreeSet<_>>();
    for machine in &named.machines {
        let id = &machine.id;
        let Some(outcome) = prepared.get_mut(id.name()) else { continue };
        let crate::network::connectivity::Bindings { values, refused } =
            private.values((id, &outcome.docker, project), (document, placement), (&claim.state().record, &hosted), &connected, work.secrets, bound).await;
        outcome.values = values;
        let refused = refused
            .into_iter()
            .map(|(app, error)| {
                let name = app.name().clone();
                outcome.blocked.insert(app);
                crate::application::LaunchFailure { app: name, source: Box::new(error) }
            })
            .collect();
        if let Some(refused) = NEVec::try_from_vec(refused) {
            failures.push((id.name().clone(), DeploymentError::Applications(refused)));
        }
    }
    let container_images = containers.iter().filter_map(|container| work.images.get(&container.image).map(|image| (&container.id, &image.digest))).collect::<Vec<_>>();
    let guarded = (named, &services, &placement.ingress, &schemas, container_images, &attachments);
    let guard = claim
        .update(|state| {
            let actual = state.release_guard(&guarded)?;
            match state.journal().require(&operation)?.receipts().last() {
                Some(NativeReceipt::ReleaseGuard { digest }) if digest != &actual =>
                    Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("the infrastructure for pending release {revision} changed after its workloads started") }),
                Some(NativeReceipt::ReleaseGuard { .. }) => Ok(actual),
                _ => {
                    state.journal_mut().receive(&operation, NativeReceipt::ReleaseGuard { digest: actual.clone() })?;
                    Ok(actual)
                }
            }
        })
        .await?;
    let routed = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            zirbana::route::Target::Process(process) => Some(process.clone()),
            _ => None,
        })
        .collect();
    for wave in &applications.waves {
        for machine in &named.machines {
            let id = &machine.id;
            let (Some(running), Some(outcome)) = (ready.get(id.name()), prepared.get_mut(id.name())) else { continue };
            let assigned = placement.runs_on(id).map(|(run, _)| &run.process.app).collect::<BTreeSet<_>>();
            let rejected = wave
                .iter()
                .filter(|app| assigned.contains(app))
                .filter_map(|app| {
                    let failure = crate::application::missing_producer(app, applications.needs.get(app), &running.processes)?;
                    outcome.blocked.insert(app.clone());
                    Some(failure)
                })
                .collect();
            if let Some(rejected) = NEVec::try_from_vec(rejected) {
                failures.push((id.name().clone(), DeploymentError::Applications(rejected)));
            }
        }
        let failed_tasks = tasks(work, wave, &release, &targets, &prepared, claim, &mut failures).await?;
        let empty = BTreeMap::new();
        let wave_hosts = named
            .machines
            .iter()
            .filter_map(|machine| {
                let id = &machine.id;
                let outcome = prepared.get(id.name())?;
                let images = release.runnable.get(id.name()).unwrap_or(&empty);
                let blocked = failed_tasks.union(&outcome.blocked).cloned().collect::<BTreeSet<_>>();
                Some((id, outcome, images, blocked))
            })
            .collect::<Vec<_>>();
        let today = Timestamp::now();
        claim
            .update(|state| {
                let journal = state.journal_mut();
                for (machine, _, images, blocked) in &wave_hosts {
                    let assigned = placement
                        .runs_on(machine)
                        .filter(|(run, _)| wave.contains(&run.process.app) && !run.once.is_task() && images.contains_key(&run.process.app) && !blocked.contains(&run.process.app));
                    for (run, copies) in assigned {
                        for replica in (1..=copies.get()).filter_map(NonZero::new) {
                            journal.intend(&process_operation(&release, machine, &run.process, Some(replica)), today, Some((*machine).clone()))?;
                        }
                    }
                }
                Ok::<_, StateFailure>(())
            })
            .await?;
        work.unsettled.extend(wave_hosts.iter().map(|(machine, outcome, ..)| (machine.name().clone(), outcome.docker.clone())));
        let host = work.host;
        let outcomes = stream::iter(wave_hosts)
            .map(async |(id, outcome, images, blocked)| {
                let runtime = Runtime {
                    values: &outcome.values,
                    images,
                    blocked: &blocked,
                    selected: wave,
                    routed: &routed,
                    origin: origins.get(id.name()).copied(),
                    devices: &outcome.devices,
                    release: revision,
                };
                let result = crate::application::deployed((&outcome.docker, &outcome.daemon, project), host, document, named, (id, placement), &runtime, bound).await;
                (id, result)
            })
            .buffer_unordered(bound.get());
        let mut outcomes = std::pin::pin!(outcomes);
        while let Some((id, result)) = outcomes.next().await {
            match result {
                Ok((launched, rejected)) => {
                    let now = Timestamp::now();
                    claim
                        .update(|state| {
                            let journal = state.journal_mut();
                            for process in &launched {
                                let action = process_operation(&release, id, &process.reference, process.replica);
                                if let Some(native) = &process.id
                                    && journal.get(&action).is_some_and(|held| held.outcome().is_none())
                                {
                                    journal.complete(&action, NativeReceipt::Process { id: native.clone(), predecessor: process.predecessor.clone() }, now)?;
                                }
                            }
                            Ok::<_, StateFailure>(())
                        })
                        .await?;
                    if let Some(report) = ready.get_mut(id.name()) {
                        report.processes.extend(launched);
                    }
                    if let Some(failures_here) = NEVec::try_from_vec(rejected) {
                        failures.push((id.name().clone(), DeploymentError::Applications(failures_here)));
                    }
                }
                Err(error) => failed(id.name(), error, &mut failures)?,
            }
        }
    }
    if failures.is_empty() {
        let backends = ready
            .iter()
            .map(|(name, outcome)| {
                (
                    name.clone(),
                    outcome.processes.iter().filter_map(|process| Some(crate::ingress::Backend { process: process.reference.clone(), id: process.id.clone()?, port: process.port? })).collect(),
                )
            })
            .collect();
        let published = Box::pin(crate::ingress::reconcile((document, project), (&paths, &origins), &engines, &backends, (claim, revision), &accounts, bound)).await;
        match published {
            Ok(()) =>
                for machine in &named.machines {
                    let id = &machine.id;
                    let (Some(outcome), Some(report)) = (prepared.get(id.name()), ready.get(id.name())) else { continue };
                    let result = async {
                        for process in &report.processes {
                            if let Some(previous) = &process.predecessor {
                                outcome.docker.retain(project, previous).await?;
                            }
                        }
                        crate::application::promote(&outcome.docker, project, &report.processes, bound).await?;
                        let declared = targets.get(id.name()).into_iter().flat_map(|resident| resident.containers.iter().map(|container| &container.id)).collect();
                        container_scope(id.name()).completed(&outcome.docker, project, &declared).await?;
                        let active = release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply);
                        let native =
                            outcome.docker.api().info().await.map_err(zirbana_docker::DockerError::from)?.id.ok_or_else(|| zirbana_docker::DockerError::Missing { subject: id.to_string() })?;
                        claim.complete(&active, NativeReceipt::Machine { identity: native }, Timestamp::now()).await?;
                        work.unsettled.remove(id.name());
                        Ok::<_, DeploymentError>(())
                    }
                    .await;
                    if let Err(error) = result {
                        failed(id.name(), error, &mut failures)?;
                    }
                },
            Err(error) => failed(target, error, &mut failures)?,
        }
    }
    if failures.is_empty() {
        claim.update(|state| state.commit_release(&operation, guard, Timestamp::now())).await?;
    }
    failures.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok((release.identity, ready, failures))
}

fn process_operation(release: &Release<'_>, machine: &Id<{ Kind::Machine }>, reference: &ProcessReference, replica: Option<NonZero<usize>>) -> zirbana_state::journal::OperationId {
    release.operation(OperationTarget::Process { machine: machine.clone(), app: reference.app.clone(), process: reference.process.clone(), replica }, OperationAction::Apply)
}

fn failed(target: &Name, error: DeploymentError, failures: &mut Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> {
    match &error {
        DeploymentError::Store(fault) if !matches!(fault, StateFailure::Lost(_) | StateFailure::Misplaced { .. } | StateFailure::Ownership(_)) => Err(error),
        _ => {
            failures.push((target.clone(), error));
            Ok(())
        }
    }
}

async fn tasks(
    work: &machines::Work<'_>,
    wave: &[Id<{ Kind::App }>],
    release: &Release<'_>,
    targets: &BTreeMap<&Name, machines::Target>,
    prepared: &BTreeMap<Name, machines::Outcome>,
    claim: &mut Claim<'_>,
    failures: &mut Vec<(Name, DeploymentError)>,
) -> Result<BTreeSet<Id<{ Kind::App }>>, DeploymentError> {
    let placement = work.runs.iter().map(|run| (&run.process, &run.on)).collect::<BTreeMap<_, _>>();
    let mut blocked = BTreeSet::new();
    for app in work.document.apps.iter().filter(|app| wave.contains(&app.id)) {
        for (name, process) in app.processes().filter(|(_, process)| process.once.is_task()) {
            let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
            let Some((machine, _)) = placement.get(&reference).and_then(|assigned| assigned.iter().next()) else { continue };
            let id = machine.name();
            if prepared.get(id).is_some_and(|outcome| outcome.blocked.contains(&app.id)) {
                blocked.insert(app.id.clone());
                break;
            }
            let task = async {
                let outcome = prepared.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                let operation = match &process.once {
                    Once::Release => release.operation(OperationTarget::Task { app: app.id.clone(), process: reference.process.clone(), replica: None }, OperationAction::Run),
                    Once::Seed { database: key } => {
                        let target = targets.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                        let (instance, spelling) = seeds::binding(app, &zirbana_placement::connection::Bindings::new(&target.instances), key)?
                            .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{reference} has no bound database request {key} on {machine}") })?;
                        let database = crate::services::database_identity(&outcome.docker, work.project, instance, spelling).await?;
                        seeds::check_cluster(&claim.state().record, instance, spelling, database)?;
                        let seed = OperationTarget::Seed { app: app.id.clone(), process: reference.process.clone(), database };
                        match seeds::recorded(claim.state(), &seed) {
                            Some((recorded, _)) => recorded.clone(),
                            None => return Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{reference} has no recorded intent for a newly created database") }),
                        }
                    }
                    Once::Continuous => return Ok(()),
                };
                let prepare = async {
                    let artifact = release.runnable.get(id).and_then(|images| images.get(&app.id)).ok_or_else(|| zirbana_docker::DockerError::Missing { subject: app.id.to_string() })?;
                    let provided = outcome.values.get(&app.id).cloned().ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                    let (variables, _) = crate::application::deployment_configuration(app, &crate::application::plain(app, Some(work.environment)), provided)?;
                    Ok((artifact, variables))
                };
                let device = outcome.devices.get(&(reference.clone(), NonZero::<usize>::MIN));
                crate::application::process::task((&outcome.docker, &outcome.daemon, work.project), app, (&reference.process, process), prepare, (device, Some(machine)), &operation, claim).await
            }
            .await;
            if let Err(error) = task {
                let error = match error {
                    DeploymentError::Store(_) => error,
                    source => app_failure(app, source),
                };
                failed(id, error, failures)?;
                blocked.insert(app.id.clone());
                break;
            }
        }
    }
    Ok(blocked)
}

async fn recover_machine(project: &zirbana_docker::Project, machine: &Name, docker: zirbana_docker::Docker) -> bool {
    let docker = docker.with_request_timeout(core::time::Duration::from(zirbana::app::process::Ready::within()));
    let recovered = docker.recover_replacements(project).await;
    if let Err(errors) = &recovered {
        errors.iter().for_each(|error| tracing::error!(%machine, %error, "container recovery failed"));
    }
    recovered.is_ok()
}

async fn recover(work: &mut machines::Work<'_>) {
    let (project, bound) = (work.project, work.bound);
    let recovering = stream::iter(core::mem::take(&mut work.unsettled))
        .map(async |(machine, docker)| {
            recover_machine(project, &machine, docker).await;
        })
        .buffer_unordered(bound.get());
    recovering.for_each(async |()| ()).await;
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod server;
