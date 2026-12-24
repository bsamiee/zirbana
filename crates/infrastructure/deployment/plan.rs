mod saved;
pub(crate) mod works;

use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::distribution::Reference;
pub use saved::Executable;
use schemars::JsonSchema;
use serde_with::DeserializeFromStr;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::project::{Declaration, Document};
use zirbana::reference::{Address, Id, Kind, LOCAL, Origin, Segment};
use zirbana_accounts::{Observation, Recorded};
use zirbana_dns::zones::Zone;
use zirbana_placement::placement::{Candidates, Placement, placed};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_provisioning::graph::Action;
use zirbana_registry::platforms::linux_architectures;
use zirbana_registry::{Client, PinnedImage};
use zirbana_state::records::Fingerprint;

use self::works::Works;
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::application::image::Builds;
use crate::apply::graph::{Planning, Proposed};
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run, SYSTEM};
use crate::inventory::holdings::Surveying;
use crate::inventory::{Reached, Stays, inventory, unread};
use crate::network::Topology;
use crate::operator::Operator;
use crate::release::{Contents, Running};
use crate::report::Plan;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Snapshot;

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
    #[must_use]
    pub const fn name(&self) -> Option<&Name> {
        match self {
            Self::Local => None,
            Self::Named(name) => Some(name),
        }
    }

    pub fn environment<'document>(&self, document: &'document Document) -> Result<Option<&'document Environment>, DeploymentError> {
        match self {
            Self::Local => Ok(None),
            Self::Named(name) => environment(document, name).map(Some),
        }
    }
}

#[derive(Clone, Copy)]
enum Review<'plan> {
    Direct,
    Capture { saves: bool },
    Execute(&'plan Executable),
    Restore(&'plan BTreeMap<Name, (Contents, Running)>),
}

pub type Apps = BTreeSet<Id<{ Kind::App }>>;

pub struct Proposal<'project> {
    plan: Plan,
    deployment: Option<Deployment<'project>>,
    opening: Option<Opening<'project>>,
    restored: Option<&'project BTreeMap<Name, (Contents, Running)>>,
}

impl core::fmt::Debug for Proposal<'_> {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { out.debug_struct("Proposal").field("plan", &self.plan).finish_non_exhaustive() }
}

impl<'project> Proposal<'project> {
    pub async fn prepare(run: &Run, document: &'project Document, (name, apps): (&Name, &Apps), host: &'project Host) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        run.bounded(async || Box::pin(observe(run, document, (named, apps), host, Review::Direct)).await).await
    }

    #[must_use]
    pub const fn report(&self) -> &Plan { &self.plan }

    pub(crate) async fn restoring(
        run: &Run,
        document: &'project Document,
        name: &Name,
        host: &'project Host,
        (restored, apps): (&'project BTreeMap<Name, (Contents, Running)>, &Apps),
    ) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        let proposal = run.bounded(async || Box::pin(observe(run, document, (named, apps), host, Review::Restore(restored))).await).await?;
        Ok(Self { restored: Some(restored), ..proposal })
    }

    pub(crate) fn basis(&self) -> Option<&BTreeMap<Address, Fingerprint>> { self.deployment.as_ref().map(|deployment| &deployment.basis) }

    pub(crate) fn into_report(self) -> Plan { self.plan }

    pub async fn apply(self, run: &Run, promotion: Option<crate::rollout::Promotion>) -> Result<crate::rollout::Applied, DeploymentError> {
        let (Self { plan, deployment, .. }, promotion) = match self.opening {
            Some(opening) => {
                let promotion = crate::apply::admit_operators(run, &self.plan, &opening, promotion).await?;
                let Opening { operator: Operator { document, host, .. }, named, apps, .. } = opening;
                let review = || self.restored.map_or(Review::Direct, Review::Restore);
                (run.bounded(async || Box::pin(observe(run, document, (named, &apps), host, review())).await).await?, promotion)
            }
            None => (self, promotion),
        };
        match deployment {
            Some(deployment) => Box::pin(crate::apply::apply(run, plan, deployment, promotion)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }
}

pub(crate) struct Opening<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub basis: Fingerprint,
}

pub(crate) struct Deployment<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub builds: Builds<'project>,
    pub schemas: SchemaInputs,
    pub scope: zirbana_state::Scope,
    pub basis: BTreeMap<Address, Fingerprint>,
    pub works: Works,
    pub contents: BTreeMap<Name, Contents>,
    pub refusals: BTreeMap<Address, String>,
    pub images: HashMap<Reference, PinnedImage>,
    pub placement: Placement,
    pub machines: BTreeMap<Name, Reached>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn environment<'document>(document: &'document Document, name: &Name) -> Result<&'document Environment, DeploymentError> {
    document.environment(name).ok_or_else(|| DeploymentError::Undeclared {
        kind: Kind::Environment,
        name: name.clone(),
        held: document.environments.iter().map(|item| item.id.name().clone()).collect(),
    })
}

pub(crate) fn placement(document: &Document, named: &Environment, native: &NativeNames) -> Result<Placement<Candidates, Candidates>, DeploymentError> {
    placed(document, named, native).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })
}

pub(crate) fn local_resources(document: &Document, native: &NativeNames) -> Result<Resources, DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: None };
    let own = document.declarations(None).into_iter().filter(|declaration| declaration.at.subject == Subject::Local);
    NEVec::try_from_vec(own.filter_map(|declaration| unavailable(&declaration, &BTreeSet::new())).collect()).map_or(Ok(()), |refusals| Err(refused(refusals)))?;
    resolved(document, SYSTEM, native).map_err(refused)
}

fn unavailable(declaration: &Declaration<'_>, hosted: &BTreeSet<Address>) -> Option<Refusal> {
    let Declaration { address, at, origin, .. } = declaration;
    let reason = match (address.kind(), origin) {
        (Kind::Volume, _) => "this engine creates a volume for each service. A declared volume is unavailable",
        (Kind::Tunnel, Origin::Existing(_)) => "a tunnel serves the routes the engine writes to it, which changes it. `adopt` takes it over",
        (Kind::Container, Origin::Existing(_) | Origin::Adopt(_)) => "Docker fixes the labels and settings of a container when it creates it, so nothing can take over one made elsewhere",
        (Kind::Daemon, Origin::Existing(_) | Origin::Adopt(_)) => "a service manager records no owner of a unit, so nothing can tell one made elsewhere from another tool's",
        (Kind::Instance, Origin::Existing(_) | Origin::Adopt(_)) if !hosted.contains(address) =>
            "a self-hosted server runs in a container, and Docker cannot hand over one made elsewhere. Name a hosted server",
        _ => return None,
    };
    Some(at.clone().refuse(reason))
}

fn unavailable_options(document: &Document, named: &Environment, hosted: &BTreeSet<Address>) -> Vec<Refusal> {
    let root = &Site::from(&named.id);
    let instances = named
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.volume.is_some())
        .map(|(index, _)| root.key("instances").index(index).key("volume").refuse("selecting a volume is unavailable"));
    let declared = document.declarations(Some(named)).into_iter().filter_map(|declaration| unavailable(&declaration, hosted));
    declared.chain(instances).collect()
}

pub(crate) fn unselectable() -> DeploymentError {
    DeploymentError::Destination { name: LOCAL.to_owned(), reason: "local plans cover the services of every app. Name an environment to select apps".to_owned() }
}

async fn observe<'project>(
    run: &Run,
    document: &'project Document,
    (named, chosen): (&'project Environment, &Apps),
    host: &'project Host,
    review: Review<'_>,
) -> Result<Proposal<'project>, DeploymentError> {
    let bound = run.parallel;
    let mut operator = Operator::open(run, document, Some(named), host, Scope::deploy(&placement(document, named, &NativeNames::default())?)).await?;
    let stored = operator.state().await;
    let mut placement = placement(document, named, &stored.as_ref().ok().map_or_default(Snapshot::native))?;
    let selecting = Change { chosen: NEBTreeSet::try_from_set(chosen.iter().map(Address::from).collect()), removed: false };
    let candidates = placement.dependencies.select(&selecting, &Evidence::default())?;
    let concerns = |subject: &Subject| selecting.chosen.is_none() || works::concerns(&candidates, false, named, subject);
    let missing = core::mem::take(&mut operator.missing).into_iter().filter(|refusal| concerns(&refusal.at.subject)).collect();
    let (accounts, project) = (&operator.accounts, &operator.project);
    let running = placement.processes.iter().map(|placed| &placed.process.app).collect::<BTreeSet<_>>();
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
    let registry = Client::new(operator.registries());
    let (mut inventory, discovered, reached, (schemas, schema_failures)) = tokio::join!(
        inventory(document, named, &placement, accounts, bound, missing),
        registry.resolve_all(references),
        crate::apply::access(&operator, named, stored, bound),
        SchemaInputs::capture(&host.root, &placement.resources.instances, bound)
    );
    for (owner, error) in schema_failures {
        inventory.settle::<()>(owner, Err(error));
    }
    let unstated = named.machines.iter().filter(|machine| !machine.uses_ssh());
    let hosted = placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(Instance::address).collect();
    let refusals = unstated
        .map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"))
        .chain(placement.resources.instances.iter().filter_map(crate::hosted::unsupported))
        .chain(unavailable_options(document, named, &hosted))
        .chain((named.scheduling == zirbana::environment::Scheduling::Cluster).then(|| Site::from(&named.id).key("scheduling").refuse("K3s deployment is unavailable")));
    inventory.failures.extend(refusals.map(DeploymentError::from));
    let mut images = HashMap::with_capacity(discovered.len());
    for (reference, answer) in discovered.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()) {
        match answer {
            Ok((image, platforms)) => {
                inventory.platforms.insert(reference.whole(), linux_architectures(&platforms));
                images.insert(reference.clone(), image);
            }
            Err(error) => {
                let reason = std::error::Report::new(error).to_string();
                let runs = apps.iter().filter(|(_, image)| **image == reference).map(|(app, _)| Address::from(Segment::App((*app).clone())));
                let containers = placement.resources.containers.iter().filter(|container| container.image == *reference).map(|container| Address::from(&container.id));
                inventory.failures.extend(runs.chain(containers).map(|user| unread(user, reason.as_str())));
            }
        }
    }
    let (reached, state) = inventory.settle(&named.id, reached).unzip();
    let reached = reached.unwrap_or_default();
    if let Some(state) = &state {
        for instance in &mut placement.resources.instances {
            let origin = crate::hosted::origin(named, instance.declared.as_ref());
            let stated = crate::hosted::stated_major(instance, origin, accounts).await;
            instance.placed.major = inventory.settle(instance.address(), stated).flatten();
            let selected = crate::hosted::select_version(instance, &inventory.databases, state);
            inventory.settle(instance.address(), selected);
        }
    }
    let topology = Topology { backend: &document.backend, environment: named, accounts };
    let (machines, assets, networks) = tokio::join!(
        inventory.observe_machines(reached, &placement, project, bound),
        async {
            match &state {
                Some(state) => crate::storage::observe(named, accounts, state, bound).await,
                None => Vec::new(),
            }
        },
        topology.observe(state.as_ref(), named.public_ingress(&placement.routes), bound),
    );
    let networks = inventory.settle(&named.id, networks).unwrap_or_default();
    inventory.connectivity = networks.into_iter().filter_map(|(name, result)| inventory.settle(Address::from(Segment::Network(name.clone())), result).map(|network| (name, network))).collect();
    for (address, found) in assets {
        let Some((found, standing)) = inventory.settle(address.clone(), found) else { continue };
        inventory.standing.extend(standing);
        inventory.assets.push((address, found));
    }
    inventory.standing.extend(state.iter().flat_map(|state| topology.standing(&inventory.connectivity, state)));
    let held = |machine: &&zirbana::machine::Machine| inventory.machines.get(machine.id.name()).is_some_and(|held| held.stands(machine));
    inventory.standing.extend(named.machines.iter().filter(held).map(|machine| Address::from(&machine.id)));
    inventory.standing.extend(crate::ingress::edge::tunnels(named).into_keys());
    if let Some(state) = &state {
        let managed = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
            Hosting::Provider(zirbana::hosting::HostedService::DigitaloceanPostgres(provider)) => Some((instance.address(), provider)),
            _ => None,
        });
        let (holdings, conflicts) = Box::pin(Surveying { named, accounts, topology, state, databases: managed.collect() }.read(bound)).await;
        inventory.holdings = holdings;
        inventory.failures.extend(conflicts);
        let is_held = |found: &Observation<Zone>, zone: &Recorded| found.identity == zone.identity && found.owning_request().is_none_or(|owner| Some(owner) == zone.owner);
        for (address, _, origin) in crate::ingress::dns::adopted(named) {
            let recorded = inventory.settle(address.clone(), state.acquired(&address, origin)).flatten();
            let stands = recorded.is_some_and(|zone| inventory.zones.iter().any(|found| is_held(found, &zone)));
            inventory.standing.extend(stands.then_some(address));
        }
    }
    let apps = apps.into_iter().map(|(id, image)| (id, image.whole())).collect();
    let assigned = inventory.assign(&placement, (document, named, selecting.clone()), &apps, (state.as_ref(), &machines), run.deadline()).await;
    if let Some(accepted) = assigned.as_ref().filter(|_| selecting.chosen.is_some()) {
        inventory.narrow(|subject| works::concerns(&accepted.selection, true, named, subject));
    }
    if let Some(accepted) = &assigned {
        inventory.failures.extend(crate::ingress::unreachable(named, accepted).into_iter().map(|(subject, error)| error.at(subject)));
        if let Some(state) = &state {
            if matches!(review, Review::Capture { .. } | Review::Execute(_)) {
                inventory.rollout(project, accepted, &named.postgres, &machines, state, bound).await;
            }
            let unusable = works::unusable(accepted, state, &topology);
            inventory.failures.extend(unusable);
            let managed = accepted.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
                Hosting::Provider(zirbana::hosting::HostedService::DigitaloceanPostgres(provider)) if concerns(&instance.address().into()) => Some((instance, provider)),
                _ => None,
            });
            let observed = stream::iter(managed)
                .map(async |(instance, provider)| {
                    let change =
                        crate::hosted::Change::observe(&document.backend, named.id.name(), (instance, crate::hosted::origin(named, instance.declared.as_ref())), provider, accounts, state).await;
                    (instance, change)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>()
                .await;
            for (instance, change) in observed {
                let Some(change) = inventory.settle(instance.address(), change) else { continue };
                inventory.standing.extend((change.action == Action::Keep).then(|| instance.address().child(Segment::Runtime)));
                inventory.managed.insert(instance.name().clone(), change);
            }
        }
    }
    if let Some(state) = &state {
        inventory.renamed.clone_from(&state.moving);
        inventory.undeclared = crate::retirement::resources::undeclared(state, named, |address| placement.dependencies.declares(address))
            .into_iter()
            .map(|address| {
                let reason = match (state.protection(&address), state.services.home(&address)) {
                    _ if state.is_borrowed(&address) => Stays::Read,
                    (Some(protected), _) => Stays::Protected(protected.clone()),
                    (None, Some(_)) => Stays::Data,
                    (None, None) => Stays::Undeclared,
                };
                (address, reason)
            })
            .collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.basis()));
    let (backend, repository) = (&document.backend, document.registry(named).map(AsRef::as_ref));
    let mut builds = Builds { registry, repository, backend, project: project.clone(), sources: None, planned: BTreeMap::new(), restored: BTreeMap::new() };
    if let Some(accepted) = assigned.as_ref().filter(|_| !inventory.blocked()) {
        let built = document.apps.iter().filter(|app| running.contains(&app.id) && concerns(&Address::from(&app.id).into()) && !matches!(app.source, Source::Image(_)));
        let hosts = |app: &App| {
            let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.keys()).map(Id::name).unique();
            on.map(|name| (name, machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|(docker, daemon, _)| (docker, &daemon.platform)))).collect::<Vec<_>>()
        };
        let recorded = if let Review::Restore(recorded) = review { recorded } else { &BTreeMap::new() };
        for app in document.apps.iter().filter(|app| running.contains(&app.id)) {
            let Some((contents, earlier)) = recorded.get(app.id.name()) else { continue };
            let engines = if matches!(app.source, Source::Image(_)) { Vec::new() } else { hosts(app) };
            let restored = builds.restore(contents, engines, app.id.name(), &earlier.images).await;
            inventory.settle(Segment::App(app.id.name().clone()), restored);
        }
        let built = built.filter(|app| !recorded.contains_key(app.id.name()));
        let engines = |app: &App| NEVec::try_from_vec(hosts(app).into_iter().map(|(_, engine)| engine).collect::<Option<Vec<_>>>()?);
        let host = Host { auth_config: operator.held.docker_auth_config.clone().or_else(|| host.auth_config.clone()), ..host.clone() };
        let reviewed = |app: &Name| if let Review::Execute(saved) = review { saved.capture_of(app) } else { None };
        let saves = matches!(review, Review::Capture { saves: true });
        let failed = Box::pin(builds.plan(&host, built.map(|app| (app, engines(app))).collect(), (reviewed, saves), bound)).await;
        inventory.failures.extend(failed.into_iter().map(|(app, error)| error.at(Segment::App(app))));
    }
    let observed = images.values();
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named(document, named, accepted, observed, inventory),
        None => Plan::unplaced(document, named, &placement, observed, inventory),
    };
    plan.record_inputs(basis, &builds, &schemas);
    let excluded = !plan.backup_unavailable() && plan.inventory().is_some_and(crate::inventory::Inventory::excludes_operators);
    let (deployment, opening) = match (assigned, state.as_ref().zip(basis)) {
        (_, Some((_, basis))) if excluded => (None, Some(Opening { operator, named, apps: chosen.clone(), basis })),
        (Some(accepted), Some((state, _))) if let Some(evidence) = plan.inventory().filter(|reviewed| !reviewed.blocked()) => {
            let key = state.key().or_else(|| if let Review::Execute(saved) = review { Some(saved.key.clone()) } else { None }).unwrap_or_else(Snapshot::fresh_key);
            let works = Works::read((document, named, host), &accepted, (evidence, &images), (&builds, &schemas), (state, &operator.held.names, key)).await?;
            let mut keyed = state.clone();
            keyed.keep_key(&works.key);
            let stated = schemas.digests().collect::<Vec<_>>();
            let covered = document.apps.iter().filter(|app| accepted.processes.iter().any(|placed| placed.process.app == app.id) && (chosen.is_empty() || chosen.contains(&app.id)));
            let contents = covered.map(|app| Ok((app.id.name().clone(), Contents::new(app, named, &accepted, &stated, &builds, &operator.held.names, &mut keyed)?)));
            let contents = contents.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
            let protected = crate::changes::protected(document, Some(named));
            let planning = Planning {
                document,
                named,
                project: &operator.project,
                topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
                placement: &accepted,
                inventory: evidence,
                machines: &machines,
                state,
                works: &works.known,
                contents: &contents,
                gateway: crate::ingress::owner(named, &accepted, state)?,
                protected: &protected,
                is_whole: chosen.is_empty(),
            };
            let Proposed { graph, scope, refusals: refused } = planning.proposed()?;
            let scope = if chosen.is_empty() && matches!(review, Review::Restore(_)) { crate::rollback::scope(&graph) } else { scope };
            let parts = state.parts(&scope)?;
            if let Review::Execute(saved) = review {
                saved.compare(&graph, &parts, state)?;
            }
            if matches!(review, Review::Capture { .. } | Review::Execute(_)) && !plan.partial() {
                plan.executable = Some(Box::new(Executable::capture((document, named, host), chosen, &graph, (&parts, &works.key)).await?));
            }
            plan.propose(accepted.selection.clone(), graph);
            (Some(Deployment { operator, named, apps: chosen.clone(), builds, schemas, scope, basis: parts, works, contents, refusals: refused, images, placement: accepted, machines }), None)
        }
        _ => (None, None),
    };
    Ok(Proposal { plan, deployment, opening, restored: None })
}

pub async fn inspect(run: &Run, document: &Document, (environment, apps): (&Target, &Apps), host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local if !apps.is_empty() => Err(unselectable()),
        Target::Local => run.bounded(async || Box::pin(LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await?.inspect()).await).await,
        Target::Named(name) => {
            let named = self::environment(document, name)?;
            Ok(run.bounded(async || Box::pin(observe(run, document, (named, apps), host, Review::Capture { saves })).await).await?.plan)
        }
    }
}
