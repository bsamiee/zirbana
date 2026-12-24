use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use tokio::sync::OnceCell;
use zirbana::app::process::Trigger;
use zirbana::environment::Environment;
use zirbana::hosting::Workload;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference, Segment};
use zirbana::route::Target;
use zirbana_docker::{Daemon, Docker};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Hosting;
use zirbana_state::encryption::StateKey;
use zirbana_state::environment::{Claim, ClaimStore, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget, ReleaseSource, Revision};

use crate::accounts::credentials::ROOT_KEY;
use crate::accounts::{Accounts, Secrets};
use crate::application::{Runtime, seeds};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, store};
use crate::machines::connections::{Connections, enrolled};
use crate::network::Topology;
use crate::plan::{Deployment, Executable, Opening};
use crate::provisioning::Provisioning;
use crate::record::Deployed;
use crate::release::{Release, app_failure};
use crate::report::Plan;
use crate::rollout::{Applied, MachineApplied, Promotion, PublishedService};
use crate::services::Services;
use crate::services::postgres::schemas::SchemaInputs;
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
) -> Result<(BTreeMap<Name, Result<server::Access, DeploymentError>>, Snapshot<Deployed>), DeploymentError> {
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
            Box::pin(topology.admit_operators(networks, &mut Provisioning { claim: &mut claim, revision: Revision::new(host.started), deadline: Some(deadline) })).await?;
            Ok(claim.state().basis()?)
        })
        .await;
    let current = crate::host::released(claim, result).await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.map(|expected| if expected == *basis { current } else { expected }), ..promotion }))
}

pub(crate) async fn apply(run: &mut Run, mut plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let Deployment { document, named, host, bound, basis, held, placement, native, machines, images, input, schemas, execution } = deployment;
    let target = named.id.name();
    let holder = host.claimant(format_args!("apply {target}"))?;
    let storage = run.bounded(async || environment_store(document, host, &held).await).await?;
    let mut claim = storage.open(target, &holder).await?;
    let authenticated = Host { auth_config: held.docker_auth_config, ..host.clone() };
    let project = crate::ownership::project(&document.backend, target);
    let approved = plan.executable.take();
    let mut rollout = machines::Rollout {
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
            for expected in promotion.and_then(|promotion| promotion.expected).into_iter().chain([basis]) {
                claim.require_basis(expected).await?;
            }
            if let Some(identity) = execution {
                let state = claim.state();
                if state.execution() == Some(&identity)
                    && state.pending().is_none()
                    && let Some(release) = state.applied()
                {
                    return Ok(Applied { plan, release: Some(release.clone()), machines: BTreeMap::new(), failures: Vec::new() });
                }
                claim.execute(identity);
            }
            let source = promotion.map(|promotion| promotion.source);
            let (release, machines, failures) = Box::pin(deploy(&mut rollout, (&plan, approved.as_deref()), &placement, machines, (input, schemas), source, &mut claim)).await?;
            Ok(Applied { plan, release: Some(release), machines, failures })
        })
        .await;
    recover(&mut rollout).await;
    crate::host::released(claim, result).await
}

async fn deploy(
    rollout: &mut machines::Rollout<'_>,
    (plan, approved): (&Plan, Option<&Executable>),
    placement: &zirbana_placement::placement::Placement,
    mut machines: BTreeMap<Name, zirbana_ssh::Client>,
    (input, captured): (Option<crate::application::image::BuildInput>, SchemaInputs),
    source: Option<ReleaseSource>,
    claim: &mut Claim<'_, Deployed>,
) -> Result<(zirbana_state::environment::DeploymentIdentity, BTreeMap<Name, MachineApplied>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let (document, named, bound) = (rollout.document, rollout.environment, rollout.bound);
    let target = named.id.name();
    let (hosts, mut engines) = match approved {
        Some(reviewed) => connect_reviewed(named, reviewed, &mut machines, claim.state(), bound).await?,
        None => (BTreeMap::new(), BTreeMap::new()),
    };
    let Resources { instances, containers, daemons } = &placement.resources;
    let mut targets = named.machines.iter().map(|machine| (machine.id.name(), machines::Target::default())).collect::<BTreeMap<_, _>>();
    for instance in instances {
        let Hosting::Machine { engine, on } = &instance.placed.hosting else { continue };
        if let Some(prior) = claim.state().contents.volumes.get(instance.name())
            && prior != on.name()
        {
            return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name()) });
        }
        let assigned = targets.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        assigned.instances.push(zirbana_placement::services::Instance { placed: *engine, ..instance.clone() });
    }
    for container in containers {
        let assigned = targets.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        assigned.containers.push(zirbana::container::Container { on: (), ..container.clone() });
    }
    let project = rollout.project;
    let (mut assignments, mut failures): (BTreeMap<_, _>, Vec<_>) = targets.iter().partition_map(|(&id, assigned)| {
        let prepared = || Ok::<_, DeploymentError>((crate::worker::routes(&assigned.instances, id)?, Services::resolve_captured(project, &assigned.instances, &named.postgres, bound, &captured)?));
        match prepared() {
            Ok(services) => itertools::Either::Left((id, services)),
            Err(error) => itertools::Either::Right((id.clone(), error)),
        }
    });
    let schemas = captured.digests().collect::<Vec<_>>();
    let scheduled = rollout.runs.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let apps = document.apps.iter().filter(|app| scheduled.contains(&app.id)).collect::<Vec<_>>();
    let processes = rollout.runs.iter().map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
    let inventory = plan.inventory().ok_or_else(|| DeploymentError::Unplaced { environment: target.clone() })?;
    let services = instances
        .iter()
        .map(|instance| {
            let name = instance.name();
            let location = match &instance.placed.hosting {
                Hosting::Machine { engine, on } => {
                    let requested = instance.postgres_installation().map_err(crate::services::postgres::invalid(name))?;
                    let image = inventory.machines.get(on.name()).and_then(|machine| machine.services.get(name)).map_or_else(
                        || {
                            let reference = requested.map_or_else(|| engine.image().clone(), |installation| installation.image());
                            crate::containers::pinned(&reference).reference
                        },
                        |service| service.image.clone(),
                    );
                    Some((engine, on, image))
                }
                Hosting::Provider(_) => None,
            };
            Ok::<_, DeploymentError>((name, instance.placed.major, location, inventory.managed.get(name).map(crate::hosted::Change::configuration)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ownership = instances.iter().map(|instance| {
        let engine = match instance.placed.hosting {
            Hosting::Machine { engine, .. } => engine,
            Hosting::Provider(_) => ServiceEngine::Postgres,
        };
        (instance, engine)
    });
    let digests = rollout.images.iter().map(|(reference, image)| (reference.to_string(), image.digest.to_string())).collect::<BTreeMap<_, _>>();
    let declared = (&document.schema, &document.backend, &document.hosted, &document.network, &document.telemetry, apps, named);
    let intent = (declared, processes, &services, &placement.ingress, source, &schemas, digests);
    let (mut release, operation) = claim
        .update(|state| {
            state.contents.declared = Some(Box::new(state.contents.declaration(state.journal(), named)));
            let release = Release::new((document, named), rollout.host, rollout.runs, &intent, rollout.secrets, state, (input, inventory))?;
            state.contents.hosts.extend(hosts);
            state.contents.record = core::mem::take(&mut state.contents.record).place(ownership)?;
            let now = Timestamp::now();
            let operation = release.begin(state, source, now)?;
            for machine in named.machines.iter().filter(|machine| engines.contains_key(machine.id.name())) {
                let id = &machine.id;
                state.journal_mut().intend(&release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply), now, Some(id.clone()))?;
            }
            Ok::<_, DeploymentError>((release, operation))
        })
        .await?;
    let revision = release.identity.revision;
    let accounts = Accounts::new(rollout.secrets, rollout.native);
    let (attachments, peerings) = match approved {
        Some(_) => Default::default(),
        None =>
            Box::pin(async {
                Box::pin(crate::storage::prepare(named, &accounts, plan.assets(), revision, claim, (bound, rollout.deadline))).await?;
                let topology = Topology { backend: &document.backend, environment: named, accounts: &accounts };
                let (attachments, peerings) = topology.prepare(named.public_ingress(&placement.routes), &mut Provisioning { claim, revision, deadline: Some(rollout.deadline) }).await?;
                failures.extend(Box::pin(server::provision(rollout, plan, &attachments, &mut machines, claim)).await?);
                let provisioning = &mut Provisioning { claim, revision, deadline: Some(rollout.deadline) };
                if let Err(error) = Box::pin(topology.reconcile_routes(&attachments, &machines, provisioning)).await {
                    failed(target, error, &mut failures)?;
                }
                initialize_engines(named, &release, &mut machines, claim, (rollout.deadline, bound), &mut engines, &mut failures).await?;
                Ok::<_, DeploymentError>((attachments, peerings))
            })
            .await?,
    };
    let machines::Admission { mut devices, interfaces, routes, failures: inadmissible } = rollout.admit(placement, &engines).await;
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
    if approved.is_some() && !failures.is_empty() {
        return Ok((release.identity, BTreeMap::new(), failures));
    }
    let (hosted, service_failures) = crate::hosted::reconcile(&inventory.managed, instances, &accounts, revision, claim, (bound, rollout.deadline)).await?;
    if !service_failures.is_empty() {
        failures.extend(service_failures);
        return Ok((release.identity, BTreeMap::new(), failures));
    }
    let routed_containers = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Declared(address) if let [Segment::Container(name)] = address.segments() => Id::try_from(name.clone()).ok(),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let retained_backends = crate::ingress::retained_backends(claim.state())?;
    let container_scope = |machine: &Name| crate::ingress::ContainerScope { origin: origins.get(machine).copied(), routed: &routed_containers, retained: retained_backends.get(machine) };
    let work = named
        .machines
        .iter()
        .filter_map(|machine| {
            let id = &machine.id;
            let (engine, (workers, requirements), destination) = (engines.get(id.name())?, assignments.remove(id.name())?, targets.get(id.name())?);
            let archived = crate::continuity::schedule::required(named, &destination.instances);
            let scopes = destination.engine_scopes(id, daemons, workers.needs_engine(&claim.state().contents.record) || archived.is_some());
            Some((id, engine, workers, requirements, destination, archived, scopes))
        })
        .collect::<Vec<_>>();
    let checksums = OnceCell::new();
    let host_engine = &rollout.host.engine;
    rollout.unsettled.extend(work.iter().map(|(id, engine, ..)| (id.name().clone(), engine.1.clone())));
    let observations = stream::iter(work)
        .map(async |(id, engine, workers, requirements, destination, archived, scopes)| {
            let observed = async {
                let entry = match approved {
                    Some(_) => None,
                    None => {
                        let (connection, ..) = engine;
                        let resolved = machines::bootstrap::destination(&zirbana_machine::Machine::from(connection.clone()), id.name()).await?;
                        let installed = machines::bootstrap::install_remote(connection, id.name(), &resolved, host_engine, &checksums, &scopes).await?;
                        Some((resolved, installed))
                    }
                };
                engine.1.recover_replacements(project, None).await?;
                Ok::<_, DeploymentError>((entry, engine.1.observe_project(project, bound).await?))
            }
            .await;
            (id, engine, workers, requirements, destination, archived, observed)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let (acquired, inspections) = tokio::join!(release.acquire(rollout.host, rollout.runs, &engines, rollout.images, bound, claim), observations);
    failures.extend(acquired?);
    let mut staged = Vec::new();
    for (id, engine, workers, requirements, destination, archived, observation) in inspections {
        let (entry, initial) = match observation {
            Ok(result) => result,
            Err(error) => {
                settle_failure(rollout, id.name()).await;
                failed(id.name(), error, &mut failures)?;
                continue;
            }
        };
        let allocation = machines::Allocation {
            ingress: container_scope(id.name()),
            private: private.publications(id),
            retain_others: approved.is_some(),
            devices: devices.remove(id.name()).unwrap_or_default(),
            revision,
            hosted: placement.runs_on(id).map(|(run, _)| run.process.app.clone()).collect(),
        };
        let has_apps = !allocation.hosted.is_empty();
        match Box::pin(destination.prepare((id, engine.clone()), requirements, rollout, allocation, initial, claim)).await {
            Ok(outcome) if outcome.failures.is_empty() => {
                staged.push((id, outcome, workers, destination, has_apps, archived, entry));
            }
            Ok(outcome) => outcome.failures.into_iter().try_for_each(|error| failed(id.name(), error, &mut failures))?,
            Err(error) => {
                settle_failure(rollout, id.name()).await;
                failed(id.name(), error, &mut failures)?;
            }
        }
    }
    let deployed = &claim.state().contents;
    let record = &deployed.record;
    let secrets = rollout.secrets;
    let root = &rollout.host.root;
    let finished = stream::iter(staged)
        .map(async |(id, outcome, mut workers, destination, has_apps, archived, entry)| {
            let result = async {
                if outcome.replaced {
                    outcome.docker.recover_replacements(project, None).await?;
                }
                if has_apps {
                    crate::application::ready_bridge(&outcome.docker, project).await?;
                }
                if let Some((resolved, installed)) = entry {
                    workers.retain(&outcome.docker, record, bound, |instance| deployed.volumes.get(instance) == Some(id.name())).await?;
                    let mover = match installed.as_deref() {
                        Some(version) => workers.daemon(id, record, version)?,
                        None => None,
                    };
                    let desired = daemons.iter().cloned().chain(mover).collect::<Vec<_>>();
                    Box::pin(machines::daemons::reconcile((&outcome.connection, &resolved.home), root, project, target, id, &desired, bound)).await?;
                    crate::continuity::schedule::schedule((&outcome.connection, &resolved.home), (&document.backend, target), archived, record, secrets).await?;
                }
                let published_services = destination
                    .instances
                    .iter()
                    .flat_map(|instance| {
                        record.instances.get(instance.name()).into_iter().flat_map(move |service| {
                            service.ports.iter().map(move |(&port, published)| PublishedService {
                                instance: instance.name().clone(),
                                port,
                                endpoint: SocketAddr::from((Ipv4Addr::LOCALHOST, published.get())),
                            })
                        })
                    })
                    .collect();
                let report = MachineApplied { host: outcome.connection.host().to_owned(), services: published_services, processes: Vec::new() };
                Ok::<_, DeploymentError>((outcome, report))
            }
            .await;
            (id, result)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let mut prepared = BTreeMap::new();
    let mut ready = BTreeMap::new();
    for (id, result) in finished {
        match result {
            Ok((outcome, report)) => {
                prepared.insert(id.name().clone(), outcome);
                ready.insert(id.name().clone(), report);
            }
            Err(error) => {
                settle_failure(rollout, id.name()).await;
                failed(id.name(), error, &mut failures)?;
            }
        }
    }
    let connected = prepared.keys().cloned().collect::<BTreeSet<_>>();
    let bindings = stream::iter(named.machines.iter().filter_map(|machine| Some((&machine.id, prepared.get(machine.id.name())?))))
        .map(async |(id, outcome)| (id, private.values((id, &outcome.docker, project), (document, placement), (record, &hosted), &connected, secrets, bound).await))
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    for (id, crate::network::connectivity::Bindings { values, refused }) in bindings {
        let Some(outcome) = prepared.get_mut(id.name()) else { continue };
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
    if approved.is_some() && !failures.is_empty() {
        return Ok((release.identity, ready, failures));
    }
    let container_images = containers.iter().filter_map(|container| rollout.images.get(&container.image).map(|image| (&container.id, &image.digest))).collect::<Vec<_>>();
    let place = named.place.iter().filter(|rule| !matches!(&rule.workload, Workload::Declared(address) if address.kind() == Kind::Process)).cloned().collect();
    let infrastructure = Environment { apps: None, place, routes: Vec::new(), overrides: Vec::new(), telemetry: None, prometheus: Vec::new(), backup: None, ..named.clone() };
    let public = placement
        .routes
        .iter()
        .filter(|route| route.route.visibility == zirbana::route::Visibility::Public)
        .map(|route| (&route.address.fqdn, (named.route_zone(&route.route), &route.route.edge)))
        .collect::<BTreeMap<_, _>>();
    let guarded = (infrastructure, &document.hosted, &document.network, &services, &placement.ingress, &schemas, container_images, &attachments, public);
    let guard = claim
        .update(|state| {
            let held = &state.contents;
            let observed = (&held.servers, &held.hosts, &held.volumes, &held.record);
            let inputs = serde_json::to_vec(&(&guarded, observed)).map_err(std::io::Error::from)?;
            let digest = state.release_guard(&inputs.into())?;
            state.journal_mut().receive(&operation, NativeReceipt::ReleaseGuard { digest: digest.clone() })?;
            Ok::<_, StateFailure>(digest)
        })
        .await?;
    let routed = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Declared(address) => ProcessReference::try_from(address).ok(),
            Target::Identity => None,
        })
        .collect();
    for wave in &placement.dependencies.waves() {
        for machine in &named.machines {
            let id = &machine.id;
            let (Some(running), Some(outcome)) = (ready.get(id.name()), prepared.get_mut(id.name())) else { continue };
            let assigned = placement.runs_on(id).map(|(run, _)| &run.process.app).collect::<BTreeSet<_>>();
            let rejected = wave
                .iter()
                .filter(|app| assigned.contains(app))
                .filter_map(|app| {
                    let failure = crate::application::missing_producer(app, &placement.dependencies.producers(app), &running.processes)?;
                    outcome.blocked.insert(app.clone());
                    Some(failure)
                })
                .collect();
            if let Some(rejected) = NEVec::try_from_vec(rejected) {
                failures.push((id.name().clone(), DeploymentError::Applications(rejected)));
            }
        }
        let failed_tasks = Box::pin(tasks(rollout, wave, &release, &targets, &prepared, claim, &mut failures)).await?;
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
                        .filter(|(run, _)| wave.contains(&run.process.app) && !run.trigger.is_task() && images.contains_key(&run.process.app) && !blocked.contains(&run.process.app));
                    for (run, copies) in assigned {
                        for replica in (1..=copies.get()).filter_map(NonZero::new) {
                            journal.intend(&process_operation(&release, machine, &run.process, Some(replica)), today, Some((*machine).clone()))?;
                        }
                    }
                }
                Ok::<_, StateFailure>(())
            })
            .await?;
        rollout.unsettled.extend(wave_hosts.iter().map(|(machine, outcome, ..)| (machine.name().clone(), outcome.docker.clone())));
        let host = rollout.host;
        let outcomes = stream::iter(wave_hosts)
            .map(async |(id, outcome, images, blocked)| {
                let runtime = Runtime {
                    values: &outcome.values,
                    images,
                    blocked: &blocked,
                    selected: wave,
                    routed: &routed,
                    protected: retained_backends.get(id.name()),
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
                                if let Some(native) = &process.id {
                                    match journal.require(&action)?.receipts().last() {
                                        Some(NativeReceipt::Process { id: recorded, .. }) if recorded == native => (),
                                        Some(NativeReceipt::Process { id: recorded, .. }) => {
                                            return Err(DeploymentError::Resource {
                                                target: Box::new(action.target),
                                                reason: format!("moved from container {recorded} to {native} while applying. Apply again to record a repair of the release"),
                                            });
                                        }
                                        _ => journal.complete(&action, NativeReceipt::Process { id: native.clone(), predecessor: process.predecessor.clone() }, now)?,
                                    }
                                }
                            }
                            Ok::<_, DeploymentError>(())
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
    let mut service_containers = BTreeMap::new();
    if failures.is_empty() {
        let published = if approved.is_some() {
            Ok(())
        } else {
            let backends = ready
                .iter()
                .map(|(name, outcome)| {
                    (
                        name.clone(),
                        outcome.processes.iter().filter_map(|process| Some(crate::ingress::Backend { process: process.reference.clone(), id: process.id.clone()?, port: process.port? })).collect(),
                    )
                })
                .collect();
            match Box::pin(crate::ingress::reconcile((document, project), (&paths, &origins), &engines, &backends, (claim, revision), &accounts, bound)).await {
                Ok(()) => {
                    let topology = Topology { backend: &document.backend, environment: named, accounts: &accounts };
                    let run = &mut Provisioning { claim, revision, deadline: Some(rollout.deadline) };
                    Box::pin(topology.close(named.public_ingress(&placement.routes), run)).await
                }
                Err(error) => Err(error),
            }
        };
        match published {
            Ok(()) => {
                let promoted = stream::iter(named.machines.iter().filter_map(|machine| {
                    let id = &machine.id;
                    Some((id, prepared.get(id.name())?, ready.get(id.name())?))
                }))
                .map(async |(id, outcome, report)| {
                    let result = async {
                        let native =
                            outcome.docker.api().info().await.map_err(zirbana_docker::DockerError::from)?.id.ok_or_else(|| zirbana_docker::DockerError::Missing { subject: id.to_string() })?;
                        if let Some(reviewed) = approved {
                            reviewed.require_machine(id.name(), Some(&native))?;
                        }
                        let active = crate::application::promote(&outcome.docker, project, &report.processes, bound).await?;
                        let running = match approved {
                            Some(reviewed) => reviewed.running_services(id.name(), project, &active)?,
                            None => {
                                let kept = targets.get(id.name()).into_iter().flat_map(|resident| resident.containers.iter().map(|container| &container.id)).collect();
                                container_scope(id.name()).completed(&outcome.docker, project, &kept).await?;
                                BTreeMap::new()
                            }
                        };
                        Ok::<_, DeploymentError>((native, running))
                    }
                    .await;
                    (id, result)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>()
                .await;
                let mut completed = Vec::new();
                for (id, result) in promoted {
                    match result {
                        Ok((native, running)) => {
                            service_containers.extend(running);
                            completed.push((id, native));
                        }
                        Err(error) => failed(id.name(), error, &mut failures)?,
                    }
                }
                if !completed.is_empty() {
                    let now = Timestamp::now();
                    claim
                        .update(|state| {
                            for (id, identity) in &completed {
                                let active = release.operation(OperationTarget::Machine((*id).clone()), OperationAction::Apply);
                                state.journal_mut().complete(&active, NativeReceipt::Machine { identity: identity.clone() }, now)?;
                            }
                            Ok::<_, StateFailure>(())
                        })
                        .await?;
                    for (id, _) in completed {
                        rollout.unsettled.remove(id.name());
                    }
                }
            }
            Err(error) => failed(target, error, &mut failures)?,
        }
    }
    if failures.is_empty() {
        claim
            .update(|state| {
                state.contents.service_containers = service_containers;
                state.commit_release(&operation, guard, Timestamp::now())
            })
            .await?;
    }
    failures.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok((release.identity, ready, failures))
}

async fn connect_reviewed(
    named: &Environment,
    reviewed: &Executable,
    machines: &mut BTreeMap<Name, zirbana_ssh::Client>,
    state: &Snapshot<Deployed>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<Name, String>, BTreeMap<Name, (zirbana_ssh::Client, Docker, Daemon)>), DeploymentError> {
    let mut connected = Vec::new();
    for machine in &named.machines {
        let name = machine.id.name();
        let connection = machines.remove(name).ok_or_else(|| server::unsupported(machine, "the reviewed SSH connection is unavailable"))?;
        let host = enrolled(machine, state, &connection)?;
        reviewed.require_ssh(name, &host)?;
        let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
        connected.push((name, host, connection, docker));
    }
    let observed = stream::iter(connected)
        .map(async |(name, host, connection, docker)| {
            let daemon = docker.daemon().await?;
            reviewed.require_machine(name, daemon.info.id.as_deref())?;
            Ok::<_, DeploymentError>((name, host, connection, docker, daemon))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (mut hosts, mut engines) = (BTreeMap::new(), BTreeMap::new());
    for outcome in observed {
        let (name, host, connection, docker, daemon) = outcome?;
        hosts.insert(name.clone(), host);
        engines.insert(name.clone(), (connection, docker, daemon));
    }
    Ok((hosts, engines))
}

async fn initialize_engines(
    named: &Environment,
    release: &Release<'_>,
    machines: &mut BTreeMap<Name, zirbana_ssh::Client>,
    claim: &mut Claim<'_, Deployed>,
    (deadline, bound): (tokio::time::Instant, NonZero<usize>),
    engines: &mut BTreeMap<Name, (zirbana_ssh::Client, Docker, Daemon)>,
    failures: &mut Vec<(Name, DeploymentError)>,
) -> Result<(), DeploymentError> {
    let connected = named.machines.iter().filter_map(|machine| Some((machine, machines.remove(machine.id.name())?))).collect::<Vec<_>>();
    if !connected.is_empty() {
        let now = Timestamp::now();
        claim
            .update(|state| {
                for (machine, _) in &connected {
                    let id = &machine.id;
                    let active = release.operation(OperationTarget::Machine(id.clone()), OperationAction::Apply);
                    state.journal_mut().intend(&active, now, Some(id.clone()))?;
                }
                Ok::<_, StateFailure>(())
            })
            .await?;
    }
    let mut awaiting = Vec::new();
    for (machine, connection) in connected {
        match server::initialization_pending(machine, claim.state()) {
            Ok(pending) => awaiting.push((machine, connection, pending)),
            Err(error) => failed(machine.id.name(), error, failures)?,
        }
    }
    let initialized = stream::iter(awaiting)
        .map(async |(machine, connection, pending)| {
            let ready = match pending {
                Some((operation, native)) => server::wait_initialized(machine, connection, deadline).await.map(|client| (client, Some((operation, native)))),
                None => Ok((connection, None)),
            };
            (machine, ready)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let mut ready = Vec::new();
    let mut completed = Vec::new();
    for (machine, outcome) in initialized {
        match outcome {
            Ok((connection, receipt)) => {
                completed.extend(receipt);
                ready.push((machine, connection));
            }
            Err(error) => failed(machine.id.name(), error, failures)?,
        }
    }
    if !completed.is_empty() {
        let now = Timestamp::now();
        claim
            .update(|state| {
                for (operation, identity) in &completed {
                    state.journal_mut().complete(operation, NativeReceipt::Machine { identity: identity.clone() }, now)?;
                }
                Ok::<_, StateFailure>(())
            })
            .await?;
    }
    let discovered = stream::iter(ready).map(async |(machine, connection)| (machine.id.name(), machines::engine(connection).await)).buffered(bound.get()).collect::<Vec<_>>().await;
    for (name, reached) in discovered {
        match reached {
            Ok(engine) => drop(engines.insert(name.clone(), engine)),
            Err(error) => failed(name, error, failures)?,
        }
    }
    Ok(())
}

async fn settle_failure(rollout: &mut machines::Rollout<'_>, machine: &Name) {
    if let Some(docker) = rollout.unsettled.get(machine).cloned()
        && recover_machine(rollout.project, machine, docker).await
    {
        rollout.unsettled.remove(machine);
    }
}

fn process_operation(release: &Release<'_>, machine: &Id<{ Kind::Machine }>, reference: &ProcessReference, replica: Option<NonZero<usize>>) -> zirbana_state::journal::OperationId {
    release.operation(OperationTarget::Process { machine: machine.clone(), app: reference.app.clone(), process: reference.process.clone(), replica }, OperationAction::Apply)
}

fn failed(target: &Name, error: DeploymentError, failures: &mut Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> {
    match error {
        DeploymentError::Store(_) => Err(error),
        _ => {
            failures.push((target.clone(), error));
            Ok(())
        }
    }
}

async fn tasks(
    rollout: &machines::Rollout<'_>,
    wave: &[Id<{ Kind::App }>],
    release: &Release<'_>,
    targets: &BTreeMap<&Name, machines::Target>,
    prepared: &BTreeMap<Name, machines::Outcome>,
    claim: &mut Claim<'_, Deployed>,
    failures: &mut Vec<(Name, DeploymentError)>,
) -> Result<BTreeSet<Id<{ Kind::App }>>, DeploymentError> {
    let placement = rollout.runs.iter().map(|run| (&run.process, &run.on)).collect::<BTreeMap<_, _>>();
    let mut blocked = BTreeSet::new();
    for app in rollout.document.apps.iter().filter(|app| wave.contains(&app.id)) {
        for (name, process) in app.processes().filter(|(_, process)| process.run.is_task()) {
            let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
            let Some((machine, _)) = placement.get(&reference).and_then(|assigned| assigned.iter().next()) else { continue };
            let id = machine.name();
            if prepared.get(id).is_some_and(|outcome| outcome.blocked.contains(&app.id)) {
                blocked.insert(app.id.clone());
                break;
            }
            let task = async {
                let outcome = prepared.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                let operation = match &process.run {
                    Trigger::Release => release.task(claim.state(), OperationTarget::Task { app: app.id.clone(), process: reference.process.clone(), replica: None }),
                    Trigger::Seed(key) => {
                        let target = targets.get(id).ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                        let (instance, native_name) = seeds::binding(app, &zirbana_placement::connection::Bindings::new(&target.instances), key)?
                            .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("{reference} has no bound database request {key} on {machine}") })?;
                        let database = seeds::database_identity(&outcome.docker, rollout.project, instance, native_name).await?;
                        seeds::check_cluster(&claim.state().contents.record, instance, native_name, database)?;
                        let seed = OperationTarget::Seed { app: app.id.clone(), process: reference.process.clone(), database };
                        match seeds::recorded(claim.state(), &seed) {
                            Some((recorded, _)) => recorded.clone(),
                            None => return Ok(()),
                        }
                    }
                    Trigger::Continuous => return Ok(()),
                };
                let prepare = async {
                    let artifact = release.runnable.get(id).and_then(|images| images.get(&app.id)).ok_or_else(|| zirbana_docker::DockerError::Missing { subject: app.id.to_string() })?;
                    let provided = outcome.values.get(&app.id).cloned().ok_or_else(|| DeploymentError::Unplaced { environment: id.clone() })?;
                    let variables = crate::application::configuration::deployed(app, rollout.environment, provided)?;
                    Ok((artifact, variables))
                };
                let device = outcome.devices.get(&(reference.clone(), NonZero::<usize>::MIN));
                crate::application::task::run((&outcome.docker, &outcome.daemon, rollout.project), app, (&reference.process, process), prepare, (device, Some(machine)), &operation, claim).await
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

async fn recover_machine(project: &zirbana_docker::Project, machine: &Name, docker: Docker) -> bool {
    let docker = docker.with_request_timeout(core::time::Duration::from(zirbana::app::process::Ready::within()));
    let recovered = docker.recover_replacements(project, None).await;
    if let Err(errors) = &recovered {
        errors.iter().for_each(|error| tracing::error!(%machine, %error, "container recovery failed"));
    }
    recovered.is_ok()
}

async fn recover(rollout: &mut machines::Rollout<'_>) {
    let (project, bound) = (rollout.project, rollout.bound);
    let recovering = stream::iter(core::mem::take(&mut rollout.unsettled))
        .map(async |(machine, docker)| {
            recover_machine(project, &machine, docker).await;
        })
        .buffer_unordered(bound.get());
    recovering.for_each(async |()| ()).await;
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod server;
