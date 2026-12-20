use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use zirbana_document::application::{Once, ROOT_KEY};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::machine::Machine;
use zirbana_document::names::Name;
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::instances::Hosting;
use zirbana_plan::resources::Resources;
use zirbana_ssh::connection::Connection;
use zirbana_state::bucket::{StateKey, Store};
use zirbana_state::environment::{EnvironmentLock, EnvironmentState, EnvironmentStore};
use zirbana_state::error::StateError;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationOutcome, OperationTarget, ReleaseSource};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::doppler::Secrets;

use crate::error::DeploymentError;
use crate::application::{Runtime, seeds};
use crate::rollout::{Applied, MachineApplied, Promotion, PublishedService};
use crate::host::{Host, Run, store};
use crate::plan::Deployment;
use crate::release::{Release, app_failure};
use crate::report::Plan;
use crate::services::{SchemaInputs, Services};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) enum Storage {
    File(PathBuf),
    Bucket(Box<(Store, StateKey)>),
}

impl Storage {
    pub(crate) async fn load(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        match &document.state {
            None => Ok(Self::File(kept(EngineHome::User(&host.home), Own::In(Subfolder::Store)))),
            Some(bucket) => {
                let root = held
                    .names
                    .get(ROOT_KEY)
                    .and_then(|value| value.expose_secret().trim().parse::<StateKey>().ok())
                    .ok_or_else(|| DeploymentError::Unsupported { target: document.backend.clone(), reason: format!("{ROOT_KEY} must contain an age identity to open the state bucket") })?;
                Ok(Self::Bucket(Box::new((store(&document.backend, bucket).await?, root))))
            }
        }
    }

    pub(crate) fn at<'store>(&'store self, backend: &'store Name) -> EnvironmentStore<'store> {
        match self {
            Self::File(store) => EnvironmentStore::File { store, backend },
            Self::Bucket(bucket) => EnvironmentStore::Bucket { store: &bucket.0, root: &bucket.1 },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn access<'machine>(
    document: &Document,
    named: &Environment,
    host: &Host,
    held: &Secrets,
    accounts: &Accounts<'_>,
    machines: impl IntoIterator<Item = &'machine Machine>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<Name, Result<server::Access, DeploymentError>>, EnvironmentState), DeploymentError> {
    let machines = machines.into_iter().filter(|machine| machine.uses_ssh());
    let storage = Storage::load(document, host, held).await?;
    let state = storage.at(&document.backend).read(named.id.name()).await?;
    let project = zirbana_docker::project::project(&document.backend, named.id.name());
    let reached = stream::iter(machines)
        .map(async |machine| {
            let opened = server::observe(&project, machine, accounts, &held.names, &state).await;
            (machine.id.name().clone(), opened)
        })
        .buffer_unordered(bound.get())
        .collect()
        .await;
    Ok((reached, state))
}

pub(crate) async fn apply(run: &mut Run, plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let Deployment { document, named, host, bound, basis, held, placement, native, machines, images, input, schemas } = deployment;
    let target = named.id.name();
    let holder = host.claimant(format_args!("apply {target}"))?;
    let storage = run.bounded(async || Storage::load(document, host, &held).await).await?;
    let (mut state, mut lock) = storage.at(&document.backend).open(target, &holder).await?;
    let authenticated = Host { auth_config: held.docker_auth_config, ..host.clone() };
    let project = zirbana_docker::project::project(&document.backend, target);
    let mut work =
        machine::Work { project: &project, document, environment: named, host: &authenticated, runs: &placement.processes, images: &images, bound, secrets: &held.names, active: None, native };
    let result = run
        .bounded(async || {
            if let Some(expected) = promotion.and_then(|promotion| promotion.expected)
                && expected != basis
            {
                return Err(StateError::Stale { expected, actual: basis }.into());
            }
            lock.require_basis(basis).await?;
            let source = promotion.map(|promotion| promotion.source);
            let (release, machines, failures) = Box::pin(deploy(&mut work, &plan, &placement, machines, (input, schemas), source, &mut state, &mut lock)).await?;
            Ok(Applied { plan, release: Some(release), machines, failures })
        })
        .await;
    recover(&mut work).await;
    crate::host::released(lock, result).await
}

async fn deploy(
    work: &mut machine::Work<'_>,
    plan: &Plan,
    placement: &zirbana_plan::placement::Placement,
    mut machines: BTreeMap<Name, Connection>,
    (input, captured): (Option<crate::application::image::BuildInput>, SchemaInputs),
    source: Option<ReleaseSource>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(zirbana_state::environment::DeploymentIdentity, BTreeMap<Name, MachineApplied>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let (document, named, bound) = (work.document, work.environment, work.bound);
    let target = named.id.name();
    let Resources { instances, containers, daemons } = &placement.resources;
    let applications = placement.applications(document).map_err(|error| DeploymentError::Unsupported { target: target.clone(), reason: error.to_string() })?;
    daemons::dependencies(target, daemons)?;
    let mut targets = named.machines.iter().map(|machine| (machine.id.name(), machine::Target::default())).collect::<BTreeMap<_, _>>();
    for instance in instances {
        let Hosting::Machine { member, on } = &instance.placed.form else { return Err(DeploymentError::Unplaced { environment: target.clone() }) };
        if let Some(prior) = state.volumes.get(instance.name())
            && prior != on.name()
        {
            return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name()) });
        }
        let assigned = targets.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        assigned.instances.push(zirbana_plan::instances::Instance { placed: *member, ..instance.clone() });
    }
    for container in containers {
        let assigned = targets.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        assigned.containers.push(zirbana_document::local::Container { on: (), ..container.clone() });
    }
    let project = work.project;
    let (mut reviewed, mut failures): (BTreeMap<_, _>, Vec<_>) = targets
        .iter()
        .map(|(&id, assigned)| {
            let prepared = || Ok::<_, DeploymentError>((crate::worker::routes(&assigned.instances, id)?, Services::resolve_captured(project, &assigned.instances, &named.postgres, bound, &captured)?));
            prepared().map(|prepared| (id, prepared)).map_err(|error| (id.clone(), error))
        })
        .partition_result();
    let schemas = captured.digests().collect::<Vec<_>>();
    let assigned = work.runs.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let settings = document.apps.iter().filter(|app| assigned.contains(&app.id)).map(|app| (&app.id, crate::application::plain(app, Some(named)))).collect::<Vec<_>>();
    let zones = named.zone.iter().chain(named.routes.iter().filter_map(|route| route.zone.as_ref())).collect::<BTreeSet<_>>();
    let policy = (&named.machine_assets, &named.networks, &named.ingress, zones, &named.postgres, &named.backup, &named.backup_policy);
    let declared = (plan.declaration()?, &policy, source, &schemas, settings, named.telemetry.as_ref().or(document.telemetry.as_ref()));
    let mut release = Release::new(document, named, work.host, work.runs, &declared, work.secrets, state, input)?;
    let revision = release.identity.revision;
    state.record = core::mem::take(&mut state.record).place(targets.values().flat_map(|target| &target.instances).map(crate::services::state_placement))?;
    let operation = lock.begin_release(state, release.identity.clone(), OperationAction::Apply, source.map(NativeReceipt::ReleaseSource), Timestamp::now()).await?;
    let accounts = Accounts::new(work.secrets, work.native);
    crate::storage::prepare(named, &accounts, plan.assets(), revision, state, lock, bound).await?;
    let planned_networks = plan.inventory().map(|evidence| &evidence.connectivity).ok_or_else(|| DeploymentError::Unplaced { environment: target.clone() })?;
    let attachments = crate::network::prepare(&document.backend, named, &accounts, planned_networks, revision, state, lock, bound).await?;
    failures.extend(server::provision(work, plan, &attachments, &mut machines, state, lock).await?);
    crate::network::reconcile_routes(&document.backend, named, &accounts, planned_networks, &attachments, &machines, revision, state, lock).await?;
    let mut engines = BTreeMap::new();
    for machine in &named.machines {
        let id = &machine.id;
        let Some(connection) = machines.remove(id.name()) else { continue };
        let active = release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply);
        lock.intend(state, &active, Timestamp::now(), Some(id.clone())).await?;
        let reached = async {
            let ready = server::initialized(machine, connection, state, lock).await?;
            machine::engine(ready).await
        }
        .await;
        match reached {
            Ok(engine) => {
                engines.insert(id.name().clone(), engine);
            }
            Err(error) => failed(id.name(), error, &mut failures)?,
        }
    }
    let machine::Admission { mut devices, interfaces, failures: rejected } = work.admit(placement, &engines).await;
    for (id, error) in rejected {
        engines.remove(&id);
        failures.push((id, error));
    }
    let origins = match crate::ingress::origins(placement, &engines, bound).await {
        Ok(origins) => origins,
        Err(error) => {
            failed(target, error, &mut failures)?;
            BTreeMap::new()
        }
    };
    let private = crate::network::connectivity::Connectivity::observe(document, named, placement, &interfaces, &attachments);
    let routed_containers = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            zirbana_document::environment::Target::Container(id) => Some(id.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let retained_backends = crate::ingress::retained_backends(state)?;
    let container_scope = |machine: &Name| crate::ingress::ContainerScope { origin: origins.get(machine).copied(), routed: &routed_containers, retained: retained_backends.get(machine) };
    failures.extend(release.acquire(work.host, work.runs, &engines, work.images, bound, (state, lock)).await?);
    let mut prepared = BTreeMap::new();
    let mut ready = BTreeMap::new();
    for machine in &named.machines {
        let id = &machine.id;
        let (Some(engine), Some((routes, services)), Some(assigned)) = (engines.get(id.name()), reviewed.remove(id.name()), targets.get(id.name())) else { continue };
        let result = async {
            let claimed_devices = devices.remove(id.name()).unwrap_or_default();
            let outcome = assigned.prepare((id, engine.clone()), services, work, container_scope(id.name()), private.publications(id), claimed_devices, state, lock).await?;
            let hosted = placement.runs_on(id).map(|(run, _)| run.process.app.clone()).collect::<BTreeSet<_>>();
            if !outcome.created_databases.is_empty() {
                seeds::acknowledge((&outcome.docker, project), document, &assigned.instances, &outcome.created_databases, revision, Some((&hosted, id)), (state, lock)).await?;
            }
            if !outcome.failures.is_empty() {
                outcome.failures.into_iter().try_for_each(|error| failed(id.name(), error, &mut failures))?;
                return Ok(None);
            }
            crate::application::replacement::recover(&outcome.docker, project, bound).await?;
            if !hosted.is_empty() {
                crate::application::ready_bridge(&outcome.docker, project).await?;
            }
            let mover = routes.daemon(id, &state.record)?;
            if mover.is_some() {
                daemons::install(&outcome.connection, id, &work.host.engine).await?;
            }
            let desired = daemons.iter().cloned().chain(mover).collect::<Vec<_>>();
            daemons::reconcile(&outcome.connection, document, named, id, &desired, bound, &work.host.engine).await?;
            let services = assigned
                .instances
                .iter()
                .flat_map(|instance| {
                    state.record.instances.get(instance.name()).into_iter().flat_map(move |record| {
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
                recover(work).await;
                failed(id.name(), error, &mut failures)?;
            }
        }
    }
    let connected = prepared.keys().cloned().collect::<BTreeSet<_>>();
    let mut unreachable = BTreeMap::<_, BTreeSet<_>>::new();
    for machine in &named.machines {
        let id = &machine.id;
        let Some(outcome) = prepared.get_mut(id.name()) else { continue };
        let crate::network::connectivity::Bindings { values, refused } = private.values((id, &outcome.docker, project), document, placement, &state.record, &connected, work.secrets, bound).await;
        outcome.values = values;
        let refused = refused
            .into_iter()
            .map(|(app, source)| {
                let name = app.name().clone();
                unreachable.entry(id.name().clone()).or_default().insert(app);
                crate::application::ApplicationFailure { app: name, source: Box::new(source) }
            })
            .collect();
        if let Some(refused) = NEVec::try_from_vec(refused) {
            failures.push((id.name().clone(), DeploymentError::Applications(refused)));
        }
    }
    let routed = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            zirbana_document::environment::Target::Process(process) => Some(process.clone()),
            _ => None,
        })
        .collect();
    for wave in &applications.waves {
        for machine in &named.machines {
            let id = &machine.id;
            let Some(running) = ready.get(id.name()) else { continue };
            let assigned = placement.runs_on(id).map(|(run, _)| &run.process.app).collect::<BTreeSet<_>>();
            let rejected = wave
                .iter()
                .filter(|app| assigned.contains(app))
                .filter_map(|app| {
                    let failure = crate::application::missing_producer(app, applications.needs.get(app), &running.processes)?;
                    unreachable.entry(id.name().clone()).or_default().insert(app.clone());
                    Some(failure)
                })
                .collect();
            if let Some(rejected) = NEVec::try_from_vec(rejected) {
                failures.push((id.name().clone(), DeploymentError::Applications(rejected)));
            }
        }
        let blocked = tasks(work, wave, &release, &targets, &prepared, &unreachable, (state, lock), &mut failures).await?;
        for machine in &named.machines {
            let id = &machine.id;
            let (Some(outcome), Some(report)) = (prepared.get(id.name()), ready.get_mut(id.name())) else { continue };
            let empty = BTreeMap::new();
            let images = release.runnable.get(id.name()).unwrap_or(&empty);
            let blocked = blocked.iter().chain(unreachable.get(id.name()).into_iter().flatten()).cloned().collect::<BTreeSet<_>>();
            let runtime =
                Runtime { values: &outcome.values, images, selected: wave, blocked: &blocked, routed: &routed, origin: origins.get(id.name()).copied(), devices: &outcome.devices, release: revision };
            for (run, slots) in
                placement.runs_on(id).filter(|(run, _)| wave.contains(&run.process.app) && !run.once.is_task() && images.contains_key(&run.process.app) && !blocked.contains(&run.process.app))
            {
                for replica in (1..=slots.get()).filter_map(NonZero::new) {
                    let operation = process_operation(&release, id, &run.process, Some(replica));
                    lock.intend(state, &operation, Timestamp::now(), Some(id.clone())).await?;
                }
            }
            work.active = Some(outcome.docker.clone());
            let result = crate::application::deployed((&outcome.docker, &outcome.daemon, project), work.host, document, named, (id, placement), &runtime, bound).await;
            match result {
                Ok((launched, rejected)) => {
                    for process in &launched {
                        let operation = process_operation(&release, id, &process.reference, process.replica);
                        if let Some(native) = &process.id
                            && state.journal().get(&operation).is_some_and(|held| held.outcome().is_none())
                        {
                            lock.complete(state, &operation, NativeReceipt::Process { id: native.clone(), predecessor: process.predecessor.clone() }, Timestamp::now()).await?;
                        }
                    }
                    report.processes.extend(launched);
                    if let Some(failures_here) = NEVec::try_from_vec(rejected) {
                        failures.push((id.name().clone(), DeploymentError::Applications(failures_here)));
                    }
                }
                Err(error) => failed(id.name(), error, &mut failures)?,
            }
            work.active = None;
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
        let published = crate::ingress::reconcile(document, named, project, (placement, &origins), &engines, &backends, state, lock, revision, &accounts, bound).await;
        match published {
            Ok(()) =>
                for machine in &named.machines {
                    let id = &machine.id;
                    let (Some(outcome), Some(report)) = (prepared.get(id.name()), ready.get(id.name())) else { continue };
                    let result = async {
                        for process in &report.processes {
                            if let Some(previous) = &process.predecessor {
                                crate::application::replacement::retain(&outcome.docker, project, previous).await?;
                            }
                        }
                        crate::application::promoted(&outcome.docker, project, &report.processes, bound).await?;
                        let declared = targets.get(id.name()).into_iter().flat_map(|target| target.containers.iter().map(|container| &container.id)).collect();
                        container_scope(id.name()).completed(&outcome.docker, project, &declared).await?;
                        let active = release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply);
                        let native = outcome.docker.info().await.map_err(zirbana_docker::error::DockerError::from)?.id.ok_or_else(|| zirbana_docker::error::DockerError::Unanswered { subject: id.to_string() })?;
                        lock.complete(state, &active, NativeReceipt::Machine { identity: native, action: None }, Timestamp::now()).await?;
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
        crate::continuity::schedule(document, named, work.host).await?;
        if state.journal().get(&operation).is_some_and(|existing| existing.outcome().is_none()) {
            let images = containers.iter().filter_map(|container| work.images.get(&container.image).map(|image| (&container.id, &image.digest))).collect::<Vec<_>>();
            let guarded = (plan.protected_scope()?, &policy, &schemas, images, &attachments);
            let known = (state.record.clone(), state.volumes.clone(), state.hosts.clone(), state.servers.clone());
            let guard = state.release_fingerprint(&guarded, &known)?.parse::<oci_spec::image::Sha256Digest>().map_err(std::io::Error::other)?.into();
            lock.receive(state, &operation, NativeReceipt::ReleaseGuard { digest: guard }).await?;
        }
        lock.finish(state, &operation, OperationOutcome::Applied, Timestamp::now()).await?;
        lock.applied(state, release.identity.clone()).await?;
    }
    failures.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok((release.identity, ready, failures))
}

fn process_operation(release: &Release<'_>, machine: &Id<{ Kind::Machine }>, reference: &ProcessReference, replica: Option<NonZero<usize>>) -> zirbana_state::journal::OperationId {
    release.operation(OperationTarget::Process { machine: machine.clone(), app: reference.app.clone(), process: reference.process.clone(), replica }, OperationAction::Apply)
}

fn failed(target: &Name, error: DeploymentError, failures: &mut Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> {
    match &error {
        DeploymentError::Store(fault) if !matches!(fault, StateError::Lost(_) | StateError::Misplaced { .. } | StateError::Ownership(_)) => Err(error),
        _ => {
            failures.push((target.clone(), error));
            Ok(())
        }
    }
}

async fn tasks(
    work: &machine::Work<'_>,
    wave: &[Id<{ Kind::App }>],
    release: &Release<'_>,
    targets: &BTreeMap<&Name, machine::Target>,
    prepared: &BTreeMap<Name, machine::Outcome>,
    unreachable: &BTreeMap<Name, BTreeSet<Id<{ Kind::App }>>>,
    (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
    failures: &mut Vec<(Name, DeploymentError)>,
) -> Result<BTreeSet<Id<{ Kind::App }>>, DeploymentError> {
    let placement = work.runs.iter().map(|run| (&run.process, &run.on)).collect::<BTreeMap<_, _>>();
    let mut blocked = BTreeSet::new();
    for app in work.document.apps.iter().filter(|app| wave.contains(&app.id)) {
        for (name, process) in app.processes().filter(|(_, process)| process.once.is_task()) {
            let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
            let Some((machine, _)) = placement.get(&reference).and_then(|assigned| assigned.iter().next()) else { continue };
            let id = machine.name();
            if unreachable.get(id).is_some_and(|apps| apps.contains(&app.id)) {
                blocked.insert(app.id.clone());
                break;
            }
            let task = async {
                let outcome = prepared.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                let operation = match &process.once {
                    Once::Release => release.operation(OperationTarget::Task { app: app.id.clone(), process: reference.process.clone(), replica: None }, OperationAction::Run),
                    Once::Seed { database } => {
                        let target = targets.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                        let (instance, spelling) = seeds::binding(app, &target.instances, database)?
                            .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{reference} has no bound database request {database} on {machine}") })?;
                        let database = crate::services::database_identity(&outcome.docker, work.project, instance, spelling).await?;
                        let seed = OperationTarget::Seed { app: app.id.clone(), process: reference.process.clone(), database };
                        match seeds::recorded(state, &seed) {
                            Some((_, held)) if matches!(held.outcome(), Some(OperationOutcome::Applied)) => return Ok(()),
                            Some((id, _)) => id.clone(),
                            None => return Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{reference} has no recorded intent for a newly created database") }),
                        }
                    }
                    Once::Continuous => return Ok(()),
                };
                let artifact = release.runnable.get(id).and_then(|images| images.get(&app.id)).ok_or_else(|| zirbana_image::error::ImageError::Unanswered { subject: app.id.to_string() })?;
                let provided = outcome.values.get(&app.id).cloned().ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                let (variables, _) = crate::application::deployment_configuration(app, &crate::application::plain(app, Some(work.environment)), provided)?;
                let device = outcome.devices.get(&(reference.clone(), NonZero::<usize>::MIN));
                crate::application::process::task(
                    (&outcome.docker, &outcome.daemon, work.project),
                    app,
                    (&reference.process, process),
                    artifact,
                    &variables,
                    device,
                    Some(machine),
                    &operation,
                    state,
                    lock,
                )
                .await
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

async fn recover(work: &mut machine::Work<'_>) {
    let Some(docker) = work.active.take() else { return };
    if let Err(errors) = zirbana_docker::group::recover_groups(&docker, work.project).await {
        errors.iter().for_each(|error| tracing::error!(%error, "service recovery failed"));
    }
    if let Err(error) = crate::application::replacement::recover(&docker, work.project, work.bound).await {
        tracing::error!(%error, "application recovery failed");
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod daemons;
mod machine;
pub(crate) mod server;
