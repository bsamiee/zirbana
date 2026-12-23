use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::PortBinding;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use validated::Validated;
use zirbana::application::source::Source;
use zirbana::definition::Document;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use zirbana::host::{Os, SYSTEM, Scope};
use zirbana::identity::{Id, Kind, LOCAL};
use zirbana::literal;
use zirbana::local::{Container, DockerStart};
use zirbana::names::Name;
use zirbana::process::{Keep, Lifetime, Restart, Start};
use zirbana_build::acquisition::{Image, select_acquisitions};
use zirbana_build::registry::Client;
use zirbana_docker::DockerError;
use zirbana_docker::access::accessed;
use zirbana_docker::container::{Wanted, wanted};
use zirbana_docker::deadline::Expiry;
use zirbana_docker::endpoint::{Daemon, Docker, Reach, configured, endpoint, observe_daemon};
use zirbana_docker::guest::{Guest, listing, running};
use zirbana_docker::project::{Project, SessionHome, project, session_labels};
use zirbana_docker::rollout::{ProjectObservation, Steps, observe_project, planned};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_service_manager::SupervisorError;
use zirbana_service_manager::endpoint::{Endpoint, contents};
use zirbana_service_manager::housekeeping::{Install, housekeeping, install};
use zirbana_service_manager::jobs::{JobKey, Status, job_path, own, resolve_programs};
use zirbana_state::environment::StateBasis;
use zirbana_state::record::Record;

use crate::application::image::BuildInput;
use crate::host::{Host, Run, locked, processors};
use crate::housekeeping::tended;
use crate::inventory::{inputs, inventory};
use crate::report::{Local, Plan};
use crate::rollout::start_guest;
use crate::services::assembly::PartLifetime;
use crate::services::{Operations, SchemaInputs, Services};
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Mode {
    Plan,
    Apply,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    Local,
    Named(Name),
}

impl core::str::FromStr for Target {
    type Err = zirbana::errors::Refusal;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            LOCAL => Ok(Self::Local),
            name => Name::try_new(name).map(Self::Named),
        }
    }
}

impl Target {
    pub fn environment<'document>(&self, document: &'document Document) -> Result<Option<&'document Environment>, DeploymentError> {
        match self {
            Self::Local => Ok(None),
            Self::Named(name) => environment(document, name).map(Some),
        }
    }
}

pub(crate) fn environment<'document>(document: &'document Document, name: &Name) -> Result<&'document Environment, DeploymentError> {
    document.environment(name).ok_or_else(|| DeploymentError::absent(document, name))
}

pub struct Proposal<'project> {
    plan: Plan,
    deployment: Option<Deployment<'project>>,
}

impl core::fmt::Debug for Proposal<'_> {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { out.debug_struct("Proposal").field("plan", &self.plan).finish_non_exhaustive() }
}

impl<'project> Proposal<'project> {
    pub async fn prepare(run: &mut Run, document: &'project Document, name: &Name, host: &'project Host, parallel: Option<NonZero<usize>>) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        let bound = parallel.map_or_else(processors, Ok)?;
        let deadline = run.deadline();
        run.bounded(async || Box::pin(observe(document, named, host, bound, deadline)).await).await
    }

    #[must_use]
    pub const fn report(&self) -> &Plan { &self.plan }

    pub async fn apply(self, run: &mut Run, promotion: Option<crate::rollout::Promotion>) -> Result<crate::rollout::Applied, DeploymentError> {
        match self.deployment {
            Some(deployment) => Box::pin(crate::remote::apply(run, self.plan, deployment, promotion)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(self.plan))),
        }
    }
}

pub(crate) struct Deployment<'project> {
    pub document: &'project Document,
    pub named: &'project Environment,
    pub host: &'project Host,
    pub bound: NonZero<usize>,
    pub input: Option<BuildInput>,
    pub schemas: SchemaInputs,
    pub native: bool,
    pub basis: StateBasis,
    pub images: HashMap<Reference, Image>,
    pub placement: zirbana_placement::placement::Placement,
    pub held: zirbana_vendors::doppler::Secrets,
    pub machines: BTreeMap<Name, zirbana_ssh::connection::Connection>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn local_resources(document: &Document) -> Result<Resources, DeploymentError> { resolved(document, SYSTEM).map_err(|refusals| DeploymentError::Refused { refusals, environment: None }) }

pub(crate) async fn local(document: &Document, host: &Host, resources: &Resources, bound: NonZero<usize>, mode: Mode) -> Result<(Local, Option<(Docker, Daemon)>), DeploymentError> {
    let home = &host.home;
    let needs = !resources.containers.is_empty() || !resources.instances.is_empty();
    let external = configured(SYSTEM, EngineHome::User(home))?.is_some();
    let (install, daemons, lock, guest) = match mode {
        Mode::Plan => {
            let (units, guest) = tokio::join!(local_daemons(document, host, resources, bound, Mode::Plan), needed(document, host, needs));
            match (units, guest) {
                (Ok((install, daemons)), Ok(guest)) => (install, daemons, None, guest),
                (Err(DeploymentError::Driver(mut errors)), Err(error)) => {
                    errors.push(error);
                    return Err(DeploymentError::Driver(errors));
                }
                (Err(error), _) => return Err(error),
                (_, Err(error)) => return Err(error.into()),
            }
        }
        Mode::Apply => {
            let (install, daemons) = local_daemons(document, host, resources, bound, Mode::Apply).await?;
            let (guest, lock) = prepare_guest(document, host, needs, bound).await?;
            (install, daemons, lock, guest)
        }
    };
    let restarting = matches!(guest, Some(Guest::Made { running: true, edits: Some(_) }));
    let held = if restarting { observe_docker(EngineHome::User(home)).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest, restarted, install, ..Local::default() };
    OptionFuture::from(matches!(mode, Mode::Apply).then(async || start_guest(document, host, opening.guest.as_ref(), bound).await)).await.transpose()?;
    drop(lock);
    let reach = external
        || match (SYSTEM, mode) {
            (Os::Linux, Mode::Plan | Mode::Apply) => true,
            (Os::Macos, Mode::Plan) => matches!(opening.guest, Some(Guest::Made { running: true, edits: _ })),
            (Os::Macos, Mode::Apply) => opening.guest.is_some(),
        };
    let reached = match (mode, held) {
        (Mode::Plan, Some(answered)) => Some(answered),
        (Mode::Apply, _) if reach && needs => docker(host).await?,
        (Mode::Plan | Mode::Apply, _) if reach => observe_docker(EngineHome::User(home)).await?,
        (Mode::Plan | Mode::Apply, _) => None,
    };
    let daemons = daemons.then(agent(host, document.local.docker.start).await?);
    Ok((Local { daemons, ..opening }, reached))
}

pub(crate) async fn local_daemons(
    document: &Document,
    host: &Host,
    resources: &Resources,
    bound: NonZero<usize>,
    mode: Mode,
) -> Result<(Vec<Install>, zirbana_service_manager::jobs::Plan), DeploymentError> {
    let environment = literal!(Name, LOCAL);
    let prefix = zirbana_service_manager::jobs::prefixed(&document.backend, &environment);
    let on = Endpoint::Here(SYSTEM);
    if matches!(mode, Mode::Apply) {
        zirbana_service_manager::jobs::recover(on, &host.home, &prefix, bound).await?;
    }
    let refused = |refusals| DeploymentError::Refused { refusals, environment: None };
    let stated = &resources.daemons;
    let found = zirbana_service_manager::endpoint::discover_programs(Endpoint::Here(SYSTEM), host.path.to_str().unwrap_or_else(|| SYSTEM.default_path()), stated, bound).await?;
    let supervised = resolve_programs(stated.clone(), &found, &Subject::Local).map_err(refused)?;
    let scheduled = resources.containers.iter().any(|container| matches!(container.lifetime, Lifetime::Expiring { .. })).then_some(Scope::User);
    let scopes = supervised.iter().map(|daemon| daemon.scope).chain(scheduled).collect::<BTreeSet<_>>();
    if matches!(mode, Mode::Apply) {
        for &scope in &scopes {
            let name = housekeeping(EngineHome::new(scope, &host.home));
            zirbana_service_manager::jobs::recover(on, &host.home, &name, bound).await?;
        }
    }
    let (install, proposed) = tokio::join!(install(&host.home, &host.engine, scopes), async {
        let seen = zirbana_service_manager::jobs::observe(on, &host.home, &prefix, &supervised, bound).await?;
        zirbana_service_manager::jobs::plan(SYSTEM, &prefix, &host.home, &supervised, &seen, &Subject::Local)
    });
    let install = install.map_or_else(Validated::Fail, Validated::Good);
    let daemons = proposed.map_or_else(Validated::Fail, Validated::Good);
    install.map2(daemons, |install, changes| (install, changes)).ok().map_err(|failures| match failures.as_ref().as_slice() {
        [SupervisorError::Refused(refusals)] => refused(refusals.clone()),
        _ => failures.into(),
    })
}

async fn observe<'project>(
    document: &'project Document,
    named: &'project Environment,
    host: &'project Host,
    bound: NonZero<usize>,
    deadline: Option<std::time::Instant>,
) -> Result<Proposal<'project>, DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) };
    let placement = zirbana_placement::placement::placed(document, named).map_err(refused)?;
    let (held, missing, native) = inputs(document, named, &placement, host).await;
    let accounts = zirbana_vendors::account::Accounts::new(&held.names, native);
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let apps = document
        .apps
        .iter()
        .filter(|app| running.contains(&app.id))
        .filter_map(|app| match &app.source {
            Source::Image(image) => Some((app.id.name(), image.reference())),
            Source::Base(_) | Source::Files(_) => None,
        })
        .collect::<BTreeMap<_, _>>();
    let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps.values().copied());
    let registry = Client::new(held.docker_auth_config.as_ref())?;
    let (mut inventory, discovered, reached, (schemas, schema_failures)) = tokio::join!(
        inventory(document, named, &placement, &accounts, bound, missing),
        registry.inspect_all(references, bound),
        crate::remote::access(document, named, host, &held, &accounts, &named.machines, bound),
        SchemaInputs::capture(&host.root, &placement.resources.instances, bound)
    );
    inventory.failures.extend(schema_failures.into_iter().map(|error| std::error::Report::new(error).to_string()));
    inventory.failures.extend(named.machines.iter().filter(|machine| !machine.uses_ssh()).map(|machine| format!("{} requires an existing server or an explicit provisioning request", machine.id)));
    inventory.failures.extend(placement.resources.instances.iter().filter_map(crate::hosted::unsupported));
    if named.scheduling == zirbana::environment::Scheduling::Cluster {
        inventory.failures.push("K3s deployment is unavailable".into());
    }
    let mut images = HashMap::with_capacity(discovered.len());
    for (reference, answer) in discovered.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()) {
        match answer {
            Ok(observed) => {
                inventory.platforms.insert(reference.whole(), observed.linux_architectures());
                images.insert(reference.clone(), observed.image);
            }
            Err(error) => inventory.failures.push(std::error::Report::new(error).to_string()),
        }
    }
    let (reached, state) = match reached {
        Ok((connections, state)) => (connections, Some(state)),
        Err(failure) => {
            inventory.failures.push(format!("environment state: {}", std::error::Report::new(failure)));
            (BTreeMap::new(), None)
        }
    };
    let project = project(&document.backend, named.id.name());
    let (machines, assets, networks) = tokio::join!(
        inventory.observe_machines(reached, &placement, &project, bound),
        async {
            match &state {
                Some(state) => crate::storage::observe(named, &accounts, state, bound).await,
                None => Vec::new(),
            }
        },
        crate::network::observe(&document.backend, named, &accounts, state.as_ref(), bound),
    );
    inventory.connectivity = networks
        .into_iter()
        .filter_map(|(name, result)| match result {
            Ok(network) => Some((name, network)),
            Err(error) => {
                inventory.failures.push(format!("network {name}: {}", std::error::Report::new(error)));
                None
            }
        })
        .collect();
    inventory.assets = assets
        .into_iter()
        .filter_map(|(key, found)| match found {
            Ok(resource) => Some((key, resource)),
            Err(error) => {
                inventory.failures.push(format!("{key}: {}", std::error::Report::new(error)));
                None
            }
        })
        .collect();
    let apps = apps.into_iter().map(|(id, image)| (id, image.whole())).collect();
    let assigned = inventory.assign(&placement, document, named, &apps, state.as_ref().map(|state| &state.volumes), deadline).await;
    if let Some(accepted) = &assigned {
        if let Err(error) = crate::ingress::preflight(named, accepted) {
            inventory.failures.push(std::error::Report::new(error).to_string());
        }
        if let Some(state) = &state {
            inventory.rollout(&project, accepted, &named.postgres, &machines, state, bound).await;
        }
    }
    let basis = state.as_ref().and_then(|state| match state.basis() {
        Ok(basis) => Some(basis),
        Err(error) => {
            inventory.failures.push(format!("environment state basis: {}", std::error::Report::new(error)));
            None
        }
    });
    let input = match &assigned {
        Some(accepted) if !inventory.partial() => crate::release::capture(document, host, &accepted.processes).await.unwrap_or_else(|error| {
            inventory.failures.push(std::error::Report::new(error).to_string());
            None
        }),
        _ => None,
    };
    let observed = images.values();
    let mut plan = match assigned.as_ref() {
        Some(chosen) => Plan::named(document, named, chosen, observed, inventory),
        None => Plan::unplaced(document, named, &placement, observed, inventory),
    };
    plan.record_inputs(basis, input.as_ref(), &schemas);
    let deployment =
        assigned.zip(basis).filter(|_| !plan.partial()).map(|(chosen, basis)| Deployment { document, named, host, bound, input, schemas, native, basis, images, placement: chosen, held, machines });
    Ok(Proposal { plan, deployment })
}

pub async fn inspect(run: &mut Run, document: &Document, environment: &Target, host: &Host) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local => {
            let bound = processors()?;
            let resources = local_resources(document)?;
            let (effects, observed) = run
                .bounded(async || {
                    let (mut effects, reached) = Box::pin(local(document, host, &resources, bound, Mode::Plan)).await?;
                    let project = project(&document.backend, &literal!(Name, LOCAL));
                    let services = Services::resolve(&host.root, &project, &resources.instances, &document.local.postgres, bound).await?;
                    effects.services = services.names().cloned().collect();
                    let observed = match reached {
                        Some((docker, daemon)) => {
                            let mut observed = observe_project(&docker, &project, bound).await?;
                            let home = EngineHome::User(&host.home);
                            observed.local_session = Some(SessionHome::new(home)?);
                            let record = if resources.instances.is_empty() {
                                Record::default()
                            } else {
                                let store = home.path(Location::Directory(Directory::Store));
                                services.credentials(zirbana_state::file::read(&store, &document.backend).await?.place(resources.instances.iter().map(crate::services::state_placement))?, &observed)?
                            };
                            let missing = services.ports().any(|(name, port)| record.instances.get(name).is_none_or(|instance| !instance.ports.contains_key(&port)));
                            let (images, steps) = if missing {
                                effects.deferred_services = true;
                                observed.retaining = true;
                                let (images, steps) = steps(&project, (&resources.containers, None), &[], &observed, (host, &docker, &daemon), PartLifetime::Durable, (None, bound)).await?;
                                (select_acquisitions(&steps, &images), steps)
                            } else {
                                let Operations { images, steps, .. } =
                                    services.changes(&record, (host, &docker, &daemon), (&resources.containers, None, None), observed.clone(), PartLifetime::Durable, None).await?;
                                (images, steps)
                            };
                            effects.acquisitions = images;
                            effects.containers = Some(steps);
                            Some(observed)
                        }
                        None => {
                            effects.deferred_services = !effects.services.is_empty();
                            if resources.containers.is_empty() && resources.instances.is_empty() {
                                effects.containers = Some(Steps::default());
                            }
                            None
                        }
                    };
                    Ok::<_, DeploymentError>((effects, observed))
                })
                .await?;
            Ok(Plan::local(document, &resources, &effects, observed.as_ref()))
        }
        Target::Named(name) => Ok(Proposal::prepare(run, document, name, host, None).await?.plan),
    }
}

pub(crate) async fn prepare_guest(document: &Document, host: &Host, needs: bool, bound: NonZero<usize>) -> Result<(Option<Guest>, Option<fs_err::File>), DeploymentError> {
    tended(&host.home, bound).await;
    let home = EngineHome::User(&host.home);
    let managed = SYSTEM == Os::Macos && configured(SYSTEM, home)?.is_none();
    let guarding = OptionFuture::from(managed.then(|| locked(home.path(Location::GuestLock), fs_err::File::lock))).await.transpose()?;
    let guest = match needed(document, host, needs).await {
        Err(DriverError::Docker(DockerError::GuestRunner { .. })) if needs => {
            zirbana_docker::guest::prepared(&host.home).await?;
            needed(document, host, needs).await?
        }
        outcome => outcome?,
    };
    Ok((guest, guarding))
}

async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, DriverError> {
    match SYSTEM {
        Os::Macos if configured(SYSTEM, EngineHome::User(&host.home))?.is_none() => {
            let home = fs_err::tokio::canonicalize(&host.home).await?;
            let listed = listing(&host.home, &host.path).await?;
            Ok(zirbana_docker::guest::guest(&document.local.docker, &home, listed.as_deref(), needs)?)
        }
        Os::Linux | Os::Macos => Ok(None),
    }
}

pub(crate) async fn docker(host: &Host) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let access = match SYSTEM {
        Os::Linux if configured(SYSTEM, home)?.is_none() => accessed(&host.home, &endpoint(SYSTEM, home)).await,
        Os::Linux | Os::Macos => Ok(None),
    };
    let granted = match access.map(Some) {
        Err(DockerError::Stopped { socket: _ }) => Ok(None),
        other => other,
    }?;
    match granted {
        None => Ok(None),
        Some(Some(mut command)) => {
            command.env(crate::host::STARTED, host.started.to_string());
            Err(DeploymentError::Regroup(Box::new(command)))
        }
        Some(None) => observe_docker(home).await,
    }
}

async fn observe_docker(home: EngineHome<'_>) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    match zirbana_docker::endpoint::local(SYSTEM, home).await? {
        None => Ok(None),
        Some(docker) => {
            let daemon = observe_daemon(&docker).await?;
            Ok(Some((docker, daemon)))
        }
    }
}

pub(crate) async fn steps(
    project: &Project,
    (containers, ingress): (&[Container<Keep<Start, Restart, NonZero<u16>>>], Option<(IpAddr, &BTreeSet<Id<{ Kind::Container }>>)>),
    parts: &[NEVec<Wanted>],
    observed: &ProjectObservation,
    (host, docker, daemon): (&Host, &Docker, &Daemon),
    lifetime: PartLifetime<'_>,
    (resolved, bound): (Option<&HashMap<Reference, Image>>, NonZero<usize>),
) -> Result<(Vec<Image>, Steps), DeploymentError> {
    let ProjectObservation { containers: held, .. } = observed;
    let expiring = containers
        .iter()
        .filter(|container| matches!(container.lifetime, Lifetime::Expiring { .. }))
        .map(|container| zirbana_docker::project::name(project, container.id.name()))
        .collect::<BTreeSet<_>>();
    let ids = held.iter().filter(|container| container.name.as_deref().is_some_and(|name| expiring.contains(name.trim_start_matches('/')))).filter_map(|container| container.id.as_deref());
    let home = match docker.reach() {
        Reach::Machine(_) => EngineHome::System,
        Reach::Socket(_) | Reach::Lima(_) => EngineHome::User(&host.home),
    };
    let current = ids.map(|id| (home.path(Location::Deadline { id }), id)).collect::<BTreeMap<_, _>>();
    let declarations = containers.iter().map(|container| (container, Expiry::declared(project, &container.id, container.lifetime).map(|expiry| expiry.record(home)))).collect::<Vec<_>>();
    let files = current.keys().chain(declarations.iter().filter_map(|(_, record)| record.as_ref())).collect::<BTreeSet<_>>();
    let read: BTreeMap<_, zirbana_docker::deadline::Record> = match docker.reach() {
        Reach::Machine(connection) => {
            let (records, unread): (Vec<_>, Vec<_>) = contents(Endpoint::Machine(connection), Scope::System, files.into_iter().map(std::path::PathBuf::as_path))
                .await?
                .into_iter()
                .map(|(file, bytes)| match zirbana::wire::read(&bytes) {
                    Ok(record) => Ok((file, record)),
                    Err(source) => Err(DockerError::Unread { file, source }),
                })
                .partition_result();
            NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().collect()
        }
        Reach::Socket(_) | Reach::Lima(_) => {
            let (records, unread): (Vec<_>, Vec<_>) = stream::iter(files)
                .map(async |file| zirbana_docker::deadline::held(file).await.map(|stored| stored.map(|record| (file.clone(), record))))
                .buffer_unordered(bound.get())
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .partition_result();
            NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().flatten().collect()
        }
    };
    let records = current.into_iter().filter_map(|(file, id)| Some((id.to_owned(), read.get(&file)?.clone()))).collect();
    let pending = declarations.into_iter().filter(|(_, record)| record.as_ref().is_none_or(|file| !read.contains_key(file))).map(|(container, _)| container).collect::<Vec<_>>();
    let answers =
        OptionFuture::from((resolved.is_none() && !pending.is_empty()).then(|| pulls(pending.iter().map(|container| &container.image), host.auth_config.as_ref(), bound))).await.transpose()?;
    let now = Timestamp::now();
    let session = lifetime.session().map(|owner| session_labels(owner, &project.to_string())).transpose()?;
    let (wanted, acquired): (Vec<_>, Vec<_>) = pending
        .iter()
        .map(|container| {
            let image = resolved
                .and_then(|images| images.get(&container.image))
                .or_else(|| answers.as_ref()?.get(&container.image))
                .ok_or_else(|| zirbana_build::ImageError::Unanswered { subject: container.image.whole() })?;
            let mut row = wanted(project, container, daemon.gateway, &image.selector(), now, held, &records)?;
            if let Some((address, _)) = ingress.filter(|(_, routed)| routed.contains(&container.id))
                && let Some(port) = container.port
            {
                let port = format!("{port}/tcp");
                row.configure(|body| {
                    let exposed = body.exposed_ports.get_or_insert_default();
                    if !exposed.contains(&port) {
                        exposed.push(port.clone());
                    }
                    let binding = PortBinding { host_ip: Some(address.to_string()), host_port: None };
                    body.host_config.get_or_insert_default().port_bindings.get_or_insert_default().entry(port).or_default().get_or_insert_default().push(binding);
                })?;
            }
            let marks = session.as_ref().filter(|_| matches!(container.lifetime, Lifetime::Ephemeral));
            row.body.labels.get_or_insert_default().extend(marks.into_iter().flat_map(Clone::clone));
            Ok::<_, DeploymentError>((row, image.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip();
    let steps = planned(project, &wanted, parts, observed)?;
    Ok((acquired, steps))
}

pub(crate) async fn pulls<'read, I>(references: I, held: Option<&SecretString>, bound: NonZero<usize>) -> Result<HashMap<&'read Reference, Image>, DeploymentError>
where I: IntoIterator<Item = &'read Reference> {
    let (images, failures) =
        Client::new(held)?.inspect_all(references, bound).await.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map::<HashMap<_, _>, Vec<_>, _, _, _>(
            |(reference, result)| match result {
                Ok(found) => Either::Left((reference, found.image)),
                Err(error) => Either::Right(error),
            },
        );
    NEVec::try_from_vec(failures).map_or(Ok(images), |errors| Err(errors.into()))
}

pub(crate) async fn agent(host: &Host, start: Option<DockerStart>) -> Result<zirbana_service_manager::jobs::Plan, DeploymentError> {
    match SYSTEM {
        Os::Macos if configured(SYSTEM, EngineHome::User(&host.home))?.is_none() => {
            let home = &host.home;
            let daemon = zirbana_docker::guest::agent(home)?;
            let name = own(daemon.id.name().as_ref());
            let held = contents(Endpoint::Here(SYSTEM), Scope::User, [job_path(SYSTEM, EngineHome::User(home), &name, daemon.keep.start).as_path()]).await?;
            let shown = zirbana_service_manager::jobs::status(Endpoint::Here(SYSTEM), Scope::User, &name).await?;
            let loaded = match shown.status {
                Status::Unloaded => BTreeMap::new(),
                Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => BTreeMap::from([(JobKey::new(name, Scope::User), shown)]),
            };
            let wanted = matches!(start, Some(DockerStart::Login)).then_some(daemon);
            let observed = zirbana_service_manager::jobs::Observed { held, loaded, ..Default::default() };
            Ok(zirbana_service_manager::jobs::plan(SYSTEM, RESOURCE_PREFIX, home, wanted.as_slice(), &observed, &Subject::Local)?)
        }
        Os::Linux | Os::Macos => Ok(zirbana_service_manager::jobs::Plan::default()),
    }
}
