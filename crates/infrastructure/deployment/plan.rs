mod saved;

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
pub use saved::Executable;
use schemars::JsonSchema;
use serde_with::DeserializeFromStr;
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::project::{Declaration, Document};
use zirbana::provider::{DnsZone, Store};
use zirbana::reference::{Kind, LOCAL, Origin};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::services::Hosting;
use zirbana_registry::PinnedImage;
use zirbana_state::environment::StateBasis;

use crate::DeploymentError;
use crate::application::image::{BuildInput, registry_client};
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run, SYSTEM, processors};
use crate::inventory::{inputs, inventory};
use crate::network::Topology;
use crate::ownership::project;
use crate::report::Plan;
use crate::services::postgres::schemas::SchemaInputs;

// --- [TYPES] ---------------------------------------------------------------------------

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
            run.bounded(async || Box::pin(LocalEnvironment::declared(document, host, Lifetime::Kept, bound).await?.plan()).await).await
        }
        Target::Named(name) => {
            let named = self::environment(document, name)?;
            let deadline = run.deadline();
            let bound = processors()?;
            Ok(run.bounded(async || Box::pin(observe(document, named, host, bound, deadline, Review::Capture)).await).await?.plan)
        }
    }
}
