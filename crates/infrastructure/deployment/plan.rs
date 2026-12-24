mod saved;

use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::PortBinding;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
pub use saved::Executable;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde_with::DeserializeFromStr;
use validated::Validated;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::app::source::Source;
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::Scope;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::project::{Declaration, Document};
use zirbana::provider::{DnsZone, Store};
use zirbana::reference::{Id, Kind, LOCAL, Origin};
use zirbana_docker::containers::name_of;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Project};
use zirbana_lima::Change;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_placement::resources::{Os, Resources, resolved};
use zirbana_placement::services::Hosting;
use zirbana_registry::PinnedImage;
use zirbana_state::environment::StateBasis;

use crate::DeploymentError;
use crate::application::image::{BuildInput, registry_client};
use crate::containers::{declared, expiry};
use crate::development::cleanup::{self, Installation};
use crate::development::guest;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, SYSTEM, processors};
use crate::inventory::{inputs, inventory};
use crate::machines::daemons::{find_programs, manager, refusals, resolve_programs, service, service_prefix};
use crate::network::Topology;
use crate::ownership::{checkout, home_identity, project};
use crate::record::Record;
use crate::report::{Local, Plan};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::Operations;
use crate::services::postgres::schemas::SchemaInputs;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Mode {
    Plan,
    Apply,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An environment's name, or local. Defaults to local")]
pub enum Target {
    #[default]
    Local,
    Named(Name),
}

impl core::str::FromStr for Target {
    type Err = zirbana::errors::InvalidValue;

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

enum Review<'plan> {
    Direct,
    Capture,
    Execute(&'plan Executable),
}

pub struct Proposal<'project> {
    plan: Plan,
    deployment: Option<Deployment<'project>>,
    opening: Option<Opening<'project>>,
}

impl core::fmt::Debug for Proposal<'_> {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { out.debug_struct("Proposal").field("plan", &self.plan).finish_non_exhaustive() }
}

impl<'project> Proposal<'project> {
    pub async fn prepare(run: &mut Run, document: &'project Document, name: &Name, host: &'project Host, parallel: Option<NonZero<usize>>) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        let bound = parallel.map_or_else(processors, Ok)?;
        let deadline = run.deadline();
        run.bounded(async || Box::pin(observe(document, named, host, bound, deadline, Review::Direct)).await).await
    }

    #[must_use]
    pub const fn report(&self) -> &Plan { &self.plan }

    pub async fn apply(self, run: &mut Run, promotion: Option<crate::rollout::Promotion>) -> Result<crate::rollout::Applied, DeploymentError> {
        let (Self { plan, deployment, .. }, promotion) = match self.opening {
            Some(opening) => {
                let promotion = crate::remote::admit_operators(run, &self.plan, &opening, promotion).await?;
                let Opening { document, named, host, bound, .. } = opening;
                let deadline = run.deadline();
                (run.bounded(async || Box::pin(observe(document, named, host, bound, deadline, Review::Direct)).await).await?, promotion)
            }
            None => (self, promotion),
        };
        match deployment {
            Some(deployment) => Box::pin(crate::remote::apply(run, plan, deployment, promotion)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }
}

pub(crate) struct Opening<'project> {
    pub document: &'project Document,
    pub named: &'project Environment,
    pub host: &'project Host,
    pub bound: NonZero<usize>,
    pub held: crate::accounts::Secrets,
    pub native: bool,
    pub basis: StateBasis,
}

pub(crate) struct Deployment<'project> {
    pub document: &'project Document,
    pub named: &'project Environment,
    pub host: &'project Host,
    pub bound: NonZero<usize>,
    pub execution: Option<oci_spec::image::Digest>,
    pub input: Option<BuildInput>,
    pub schemas: SchemaInputs,
    pub native: bool,
    pub basis: StateBasis,
    pub images: HashMap<Reference, PinnedImage>,
    pub placement: zirbana_placement::placement::Placement,
    pub held: crate::accounts::Secrets,
    pub machines: BTreeMap<Name, zirbana_ssh::Client>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn environment<'document>(document: &'document Document, name: &Name) -> Result<&'document Environment, DeploymentError> {
    document.environment(name).ok_or_else(|| DeploymentError::absent(document, name))
}

pub(crate) fn local_resources(document: &Document) -> Result<Resources, DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: None };
    let own = document.declarations(None).into_iter().filter(|declaration| declaration.at.subject == Subject::Local);
    NEVec::try_from_vec(own.flat_map(|declaration| unavailable(&declaration)).collect()).map_or(Ok(()), |refusals| Err(refused(refusals)))?;
    resolved(document, SYSTEM).map_err(refused)
}

fn unavailable(declaration: &Declaration<'_>) -> Vec<Refusal> {
    let Declaration { address, at, origin, .. } = declaration;
    let origin = match (address.kind(), origin) {
        (Kind::Volume, _) => Some("this engine creates a volume for each service. A declared volume is unavailable"),
        (_, Origin::Create) | (Kind::Machine | Kind::Zone, _) | (Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Network | Kind::Subnet | Kind::Gateway, Origin::Adopt(_)) => None,
        (Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Network | Kind::Subnet | Kind::Gateway, Origin::Existing(_)) =>
            Some("reading this object through `existing` is unavailable. `adopt` takes it over"),
        (_, Origin::Existing(_) | Origin::Adopt(_)) => Some("using an existing object here is unavailable"),
    };
    let renamed = (!declaration.aliases().is_empty()).then_some("moving a recorded object to a new address through `aliases` is unavailable");
    let protected = declaration.is_protected().then_some("protecting a recorded object through `protect` is unavailable");
    [origin, renamed, protected].into_iter().flatten().map(|reason| at.clone().refuse(reason)).collect()
}

fn unavailable_options(document: &Document, named: &Environment) -> Vec<Refusal> {
    let root = &Site::from(&named.id);
    let zones = iter::chain(
        named.zone.iter().map(|zone| (root.key("zone"), zone)),
        named.routes.iter().enumerate().filter_map(|(index, route)| Some((root.key("routes").index(index).key("zone"), route.zone.as_ref()?))),
    );
    let zones = zones.filter_map(|(at, zone)| match (zone, zone.managed()?.0) {
        (_, Origin::Create) | (DnsZone::Aws(_) | DnsZone::Google(_), Origin::Existing(_)) => None,
        (DnsZone::Aws(_) | DnsZone::Google(_), Origin::Adopt(_)) => Some(at.refuse("managing a DNS zone through `adopt` is unavailable. `existing` reads it and manages the records of its routes")),
        (_, Origin::Existing(_) | Origin::Adopt(_)) => Some(at.refuse("selecting a DNS zone by its native ID is unavailable at this provider. The engine finds the zone by its domain")),
    });
    let instances = named
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.volume.is_some())
        .map(|(index, _)| root.key("instances").index(index).key("volume").refuse("selecting a volume is unavailable"));
    let overrides = named.overrides.iter().enumerate().flat_map(|(index, stated)| {
        let at = root.key("overrides").index(index).key("resources");
        stated.resources.keys().map(move |key| at.key(key).refuse("using an existing database or bucket is unavailable"))
    });
    let registry = document.registry(named).map(|repository| {
        let at = if named.registry.is_some() { root.key("registry") } else { Site::from(Subject::Backend).key("registry") };
        at.refuse(format!("publishing built images to `{repository}` is unavailable"))
    });
    let backup = named
        .backup
        .as_ref()
        .filter(|backups| matches!(backups.store, Store::Google(_) | Store::Azure(_)))
        .map(|backups| root.keys(&["backup", "store"]).refuse(format!("archiving databases to `{}` is unavailable", backups.store.name())));
    let state = document.state.as_ref().filter(|store| matches!(store, Store::Google(_) | Store::Azure(_) | Store::Postgres(_)));
    let state = state.map(|store| Site::from(Subject::Backend).key("state").refuse(format!("keeping state in `{}` is unavailable", store.name())));
    let declared = document.declarations(Some(named)).into_iter().flat_map(|declaration| unavailable(&declaration));
    declared.chain(zones).chain(instances).chain(overrides).chain(registry).chain(backup).chain(state).collect()
}

pub(crate) async fn local_workloads(document: &Document, host: &Host, bound: NonZero<usize>) -> Result<Resources, DeploymentError> {
    let resources = local_resources(document)?;
    let found = find_programs(&Machine::Local, &host.path, &resources.daemons, bound).await?;
    let daemons = resolve_programs(resources.daemons, &found).map_err(|refusals| DeploymentError::Refused { refusals, environment: None })?;
    Ok(Resources { daemons, ..resources })
}

pub(crate) async fn local(document: &Document, host: &Host, resources: &Resources, bound: NonZero<usize>, mode: Mode) -> Result<(Local, Option<(Docker, Daemon)>), DeploymentError> {
    let home = &host.home;
    let needs = !resources.containers.is_empty() || !resources.instances.is_empty();
    let external = guest::endpoint(EngineHome::User(home))?.is_some();
    let (install, daemons, lock, change) = match mode {
        Mode::Plan => {
            let (units, change) = tokio::join!(local_daemons(document, host, resources, bound, Mode::Plan), guest::needed(document, host, needs));
            match (units, change) {
                (Ok((install, daemons)), Ok(change)) => (install, daemons, None, change),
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
            let (change, lock) = guest::prepare_guest(document, host, needs, bound).await?;
            (install, daemons, lock, change)
        }
    };
    let restarts = change.as_ref().is_some_and(Change::restarts);
    let held = if restarts { guest::observe(EngineHome::User(home)).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => guest::running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest: change, restarted, install, ..Local::default() };
    OptionFuture::from(matches!(mode, Mode::Apply).then(async || guest::start_guest(document, host, opening.guest.as_ref(), bound).await)).await.transpose()?;
    drop(lock);
    let reach = external
        || match (SYSTEM, mode) {
            (Os::Linux, Mode::Plan | Mode::Apply) => true,
            (Os::Macos, Mode::Plan) => opening.guest.as_ref().is_some_and(Change::keeps_running),
            (Os::Macos, Mode::Apply) => opening.guest.is_some(),
        };
    let reached = match (mode, held) {
        (Mode::Plan, Some(answered)) => Some(answered),
        (Mode::Apply, _) if reach && needs => guest::docker(EngineHome::User(home)).await?,
        (Mode::Plan | Mode::Apply, _) if reach => guest::observe(EngineHome::User(home)).await?,
        (Mode::Plan | Mode::Apply, _) => None,
    };
    let daemons = daemons.then(guest::agent(host, document.local.docker.start).await?);
    Ok((Local { daemons, ..opening }, reached))
}

pub(crate) async fn local_daemons(
    document: &Document,
    host: &Host,
    resources: &Resources,
    bound: NonZero<usize>,
    mode: Mode,
) -> Result<(Vec<Installation>, zirbana_service_manager::plan::Plan), DeploymentError> {
    let prefix = service_prefix(&checkout(&document.backend, &host.root));
    let services = manager(Machine::Local, &host.home);
    if matches!(mode, Mode::Apply) {
        services.recover(&prefix, bound).await?;
    }
    let refused = |refusals| DeploymentError::Refused { refusals, environment: None };
    let scheduled = resources.containers.iter().any(|container| matches!(container.lifetime, Lifetime::Expiring { .. })).then_some(Scope::User);
    let scopes = resources.daemons.iter().map(|daemon| daemon.scope).chain(scheduled).collect::<BTreeSet<_>>();
    let wanted = resources.daemons.iter().map(|daemon| service(&prefix, daemon, &host.home, &host.root)).collect::<Vec<_>>();
    let (installed, proposed) = tokio::join!(cleanup::installations(&host.home, &host.engine, scopes), async {
        let observation = services.observe(&prefix, &wanted, bound).await?;
        services.plan(&prefix, &wanted, &observation)
    });
    let installed = installed.map_or_else(Validated::Fail, Validated::Good);
    let proposed = proposed.map_or_else(Validated::Fail, Validated::Good);
    installed.map2(proposed, |installations, plan| (installations, plan)).ok().map_err(|failures| refusals(failures, &prefix).map_or_else(DeploymentError::from, refused))
}

async fn observe<'project>(
    document: &'project Document,
    named: &'project Environment,
    host: &'project Host,
    bound: NonZero<usize>,
    deadline: Option<std::time::Instant>,
    review: Review<'_>,
) -> Result<Proposal<'project>, DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) };
    let mut placement = zirbana_placement::placement::placed(document, named).map_err(refused)?;
    let (held, missing, native) = inputs(document, named, &placement, host).await;
    let accounts = crate::accounts::Accounts::new(&held.names, native);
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
    let registry = registry_client(held.docker_auth_config.as_ref())?;
    let (mut inventory, discovered, reached, (schemas, schema_failures)) = tokio::join!(
        inventory(document, named, &placement, &accounts, bound, missing),
        registry.inspect_all(references, bound),
        crate::remote::access(document, named, host, &held, &accounts, &named.machines, bound),
        SchemaInputs::capture(&host.root, &placement.resources.instances, bound)
    );
    inventory.failures.extend(schema_failures.into_iter().map(|error| std::error::Report::new(error).to_string()));
    inventory
        .failures
        .extend(named.machines.iter().filter(|machine| !machine.uses_ssh()).map(|machine| format!("{} states neither the image a new server launches from nor the ID of an existing one", machine.id)));
    inventory.failures.extend(placement.resources.instances.iter().filter_map(crate::hosted::unsupported));
    inventory.failures.extend(unavailable_options(document, named).iter().map(ToString::to_string));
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
    if let Some(state) = &state {
        let versions = placement.resources.instances.iter_mut().filter_map(|instance| crate::hosted::select_version(instance, &inventory.databases, state).err());
        inventory.failures.extend(versions.map(|error| std::error::Report::new(error).to_string()));
    }
    let project = project(&document.backend, named.id.name());
    let topology = Topology { backend: &document.backend, environment: named, accounts: &accounts };
    let (machines, assets, networks) = tokio::join!(
        inventory.observe_machines(reached, &placement, &project, bound),
        async {
            match &state {
                Some(state) => crate::storage::observe(named, &accounts, state, bound).await,
                None => Vec::new(),
            }
        },
        topology.observe(state.as_ref(), named.public_ingress(&placement.routes), bound),
    );
    let networks = networks.unwrap_or_else(|error| {
        inventory.failures.push(std::error::Report::new(error).to_string());
        BTreeMap::new()
    });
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
    let assigned = inventory.assign(&placement, document, named, &apps, state.as_ref().map(|state| &state.contents.volumes), deadline).await;
    if let Some(accepted) = &assigned {
        if let Err(error) = crate::ingress::preflight(named, accepted) {
            inventory.failures.push(std::error::Report::new(error).to_string());
        }
        if let Some(state) = &state {
            inventory.rollout(&project, accepted, &named.postgres, &machines, state, bound).await;
            let managed = accepted.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
                Hosting::Provider(zirbana::hosting::HostedService::DigitaloceanPostgres(provider)) => Some((instance, provider)),
                _ => None,
            });
            let observed = stream::iter(managed)
                .map(async |(instance, provider)| {
                    let change = crate::hosted::Change::observe(&document.backend, named.id.name(), instance, provider, &accounts, state).await;
                    (instance.name(), change)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>()
                .await;
            for (name, change) in observed {
                match change {
                    Ok(change) => drop(inventory.managed.insert(name.clone(), change)),
                    Err(error) => inventory.failures.push(std::error::Report::new(error).to_string()),
                }
            }
        }
    }
    if let Some(state) = &state {
        let hosted = placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(|instance| instance.name().clone()).collect();
        match crate::retirement::resources::undeclared(state, named, &hosted, &accounts, &project).await {
            Ok(undeclared) => inventory.undeclared = undeclared,
            Err(error) => inventory.failures.push(std::error::Report::new(error).to_string()),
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
        Some(accepted) if !inventory.partial() => crate::release::capture(document, host, &accepted.processes, bound).await.unwrap_or_else(|error| {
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
    let excluded = !plan.backup_unavailable() && plan.inventory().is_some_and(crate::inventory::Inventory::excludes_operators);
    let (deployment, opening) = match (assigned, state.as_ref().zip(basis)) {
        (Some(chosen), Some((state, basis))) if !plan.partial() => {
            let mut deployment = Deployment { document, named, host, bound, execution: None, input, schemas, native, basis, images, placement: chosen, held, machines };
            if !matches!(review, Review::Direct) {
                plan.executable = Executable::capture(&deployment, &plan, state).await?.map(Box::new);
                if let Review::Execute(saved) = review {
                    deployment.execution = Some(saved.compare(&plan, state)?);
                }
            }
            (Some(deployment), None)
        }
        (_, Some((_, basis))) if excluded => (None, Some(Opening { document, named, host, bound, held, native, basis })),
        _ => (None, None),
    };
    Ok(Proposal { plan, deployment, opening })
}

pub async fn inspect(run: &mut Run, document: &Document, environment: &Target, host: &Host) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local => {
            let bound = processors()?;
            run.bounded(async || {
                let resources = local_workloads(document, host, bound).await?;
                let (mut effects, reached) = Box::pin(local(document, host, &resources, bound, Mode::Plan)).await?;
                let project = checkout(&document.backend, &host.root);
                let services = Services::resolve(&host.root, &project, &resources.instances, &document.local.postgres, bound).await?;
                effects.services = services.names().cloned().collect();
                let observed = match reached {
                    Some((docker, daemon)) => {
                        let mut observed = docker.observe_project(&project, bound).await?;
                        observed.home = Some(home_identity(EngineHome::User(&host.home))?);
                        let record = if resources.instances.is_empty() {
                            Record::default()
                        } else {
                            let placed = resources.instances.iter().map(|instance| (instance, instance.placed));
                            services.credentials(zirbana_state::file::read::<Record>(&host.records(&project), &document.backend).await?.place(placed)?, &observed)?
                        };
                        let missing = services.ports().any(|(name, port)| record.instances.get(name).is_none_or(|instance| !instance.ports.contains_key(&port)));
                        let (images, plan) = if missing {
                            effects.deferred_services = true;
                            observed.retain_others = true;
                            let (images, plan) = container_plan(&project, (&resources.containers, None), &[], &observed, (host, &docker, &daemon), ServiceLifetime::Durable, (None, bound)).await?;
                            (plan.images(&images)?, plan)
                        } else {
                            let Operations { images, plan, .. } =
                                services.changes(&record, (host, &docker, &daemon), (&resources.containers, None, None), observed.clone(), ServiceLifetime::Durable, None).await?;
                            (images, plan)
                        };
                        effects.acquisitions = images;
                        effects.containers = Some(plan);
                        Some(observed)
                    }
                    None => {
                        effects.deferred_services = !effects.services.is_empty();
                        if resources.containers.is_empty() && resources.instances.is_empty() {
                            effects.containers = Some(zirbana_docker::projects::plan::Plan::default());
                        }
                        None
                    }
                };
                Ok(Plan::local(document, &resources, &effects, observed.as_ref()))
            })
            .await
        }
        Target::Named(name) => {
            let named = self::environment(document, name)?;
            let deadline = run.deadline();
            let bound = processors()?;
            Ok(run.bounded(async || Box::pin(observe(document, named, host, bound, deadline, Review::Capture)).await).await?.plan)
        }
    }
}

pub(crate) async fn container_plan(
    project: &Project,
    (containers, ingress): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], Option<(IpAddr, &BTreeSet<Id<{ Kind::Container }>>)>),
    parts: &[NEVec<ContainerSpec>],
    observed: &Observation,
    (host, docker, daemon): (&Host, &Docker, &Daemon),
    lifetime: ServiceLifetime<'_>,
    (resolved, bound): (Option<&HashMap<Reference, PinnedImage>>, NonZero<usize>),
) -> Result<(Vec<PinnedImage>, zirbana_docker::projects::plan::Plan), DeploymentError> {
    let held = observed.containers.as_slice();
    let home = match docker.host() {
        zirbana_docker::Host::Ssh(_) => EngineHome::System,
        _ => EngineHome::User(&host.home),
    };
    let folder = home.path(Location::Directory(Directory::Deadlines));
    let expired = containers
        .iter()
        .filter_map(|container| {
            expiry(container.lifetime).map(|expiry| expiry.map(|expiring| (project.container_name(container.id.name()), expiring.record(project, &container.id.to_string(), &folder)))).transpose()
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let current = held
        .iter()
        .filter(|container| name_of(container).is_some_and(|name| expired.contains_key(name)))
        .filter_map(|container| container.id.as_deref())
        .map(|id| (home.path(Location::Deadline { id }), id))
        .collect::<BTreeMap<_, _>>();
    let read = read_deadlines(docker.host(), current.keys().chain(expired.values()).collect(), bound).await?;
    let deadlines = current.into_iter().filter_map(|(file, id)| Some((id.to_owned(), read.get(&file)?.clone()))).collect::<BTreeMap<_, _>>();
    let has_expired = |container: &Container<Supervision<Start, Restart, NonZero<u16>>>| expired.get(&project.container_name(container.id.name())).is_some_and(|file| read.contains_key(file));
    let pending = containers.iter().filter(|container| !has_expired(container)).collect::<Vec<_>>();
    let answers = OptionFuture::from(
        (resolved.is_none() && !pending.is_empty()).then(|| resolve_images((docker, &daemon.platform), pending.iter().map(|container| &container.image), host.auth_config.as_ref(), bound)),
    )
    .await
    .transpose()?;
    let now = Timestamp::now();
    let (wanted, acquired): (Vec<_>, Vec<_>) = pending
        .iter()
        .map(|container| {
            let image = resolved
                .and_then(|images| images.get(&container.image))
                .or_else(|| answers.as_ref()?.get(&container.image))
                .ok_or_else(|| DockerError::Missing { subject: container.image.whole() })?;
            let mut row = declared(project, container, daemon.gateway, &image.into(), now, (held, &deadlines))?;
            if let Some((address, _)) = ingress.filter(|(_, routed)| routed.contains(&container.id))
                && let Some(port) = container.port
            {
                let port = format!("{port}/tcp");
                let exposed = row.body.exposed_ports.get_or_insert_default();
                if !exposed.contains(&port) {
                    exposed.push(port.clone());
                }
                let binding = PortBinding { host_ip: Some(address.to_string()), host_port: None };
                row.body.host_config.get_or_insert_default().port_bindings.get_or_insert_default().entry(port).or_default().get_or_insert_default().push(binding);
            }
            if let Some(owner) = lifetime.session().filter(|_| matches!(container.lifetime, Lifetime::Ephemeral)) {
                row.project = row.project.owned_by(owner.clone());
            }
            Ok::<_, DeploymentError>((row, image.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip();
    Ok((acquired, zirbana_docker::projects::plan::Plan::new(project, &wanted, parts, observed)?))
}

async fn read_deadlines(host: &zirbana_docker::Host, files: BTreeSet<&PathBuf>, bound: NonZero<usize>) -> Result<BTreeMap<PathBuf, Deadline>, DeploymentError> {
    let (deadlines, unread): (Vec<_>, Vec<_>) = match host {
        zirbana_docker::Host::Ssh(connection) => Machine::from(connection.clone())
            .read_all(files.into_iter().map(PathBuf::as_path), Privilege::Root)
            .await?
            .into_iter()
            .map(|(file, bytes)| Deadline::decode(&file, &bytes).map(|deadline| Some((file, deadline))))
            .partition_result(),
        _ => stream::iter(files)
            .map(async |file| Deadline::read(file).await.map(|stored| stored.map(|deadline| (file.clone(), deadline))))
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result(),
    };
    NEVec::try_from_vec(unread).map_or(Ok(deadlines), |failures| Err(failures.into())).map(|deadlines| deadlines.into_iter().flatten().collect())
}

pub(crate) async fn resolve_images<'read>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    held: Option<&SecretString>,
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, PinnedImage>, DeploymentError> {
    let registry = registry_client(held)?;
    let (mut images, missing): (HashMap<_, _>, Vec<_>) = stream::iter(references.into_iter().unique())
        .map(async |reference| {
            if reference.digest().is_some() {
                let mut pinned = PinnedImage::parse(&reference.whole())?;
                if docker.image(&pinned.reference, Some(platform)).await?.is_some_and(|image| image.has_digest(&pinned.digest)) {
                    pinned.credential = registry.credential(reference).ok().flatten();
                    return Ok(Either::Left((reference, pinned)));
                }
            }
            Ok::<_, DeploymentError>(Either::Right(reference))
        })
        .buffer_unordered(bound.get())
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .partition_map(core::convert::identity);
    let (resolved, failures): (Vec<_>, Vec<_>) =
        registry.inspect_all(missing, bound).await.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map(|(reference, result)| match result {
            Ok(found) => Either::Left((reference, found.image)),
            Err(error) => Either::Right(error),
        });
    images.extend(resolved);
    NEVec::try_from_vec(failures).map_or(Ok(images), |errors| Err(errors.into()))
}
