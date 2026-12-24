mod saved;
pub(crate) mod works;

use core::num::NonZero;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use itertools::{Either, Itertools};
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Platform};
pub use saved::Executable;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde_with::DeserializeFromStr;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::environment::{Environment, Scheduling};
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::project::{Declaration, Document};
use zirbana::reference::{Address, Id, Kind, LOCAL, Origin, Segment};
use zirbana_placement::placement::{Candidates, Placement, placed};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Instance, InstancePlacement, NativeNames, ServicePlacement};
use zirbana_registry::platforms::linux_architectures;
use zirbana_registry::{Client, PinnedImage, RegistryError};
use zirbana_state::records::Fingerprint;

use crate::accounts::requirements::Scope;
use crate::application::image::Builds;
use crate::apply::graph::{Assignment, Planning, Proposed};
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run, SYSTEM};
use crate::inventory::{Inventory, Reached, Stays, inventory, unread};
use crate::operator::Operator;
use crate::release::{Contents, Running};
use crate::report::Plan;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Snapshot;
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An environment's name, or local. Defaults to local")]
pub enum Target {
    #[default]
    Local,
    Named(Name),
}

impl FromStr for Target {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { if text == LOCAL { Ok(Self::Local) } else { Name::try_new(text).map(Self::Named) } }
}

impl Target {
    #[must_use]
    pub const fn name(&self) -> Option<&Name> { if let Self::Named(name) = self { Some(name) } else { None } }

    pub fn environment<'document>(&self, document: &'document Document) -> Result<Option<&'document Environment>, DeploymentError> { self.name().map(|name| environment(document, name)).transpose() }
}

#[derive(Clone, Copy)]
enum Review<'plan> {
    Direct,
    Capture { saves: bool },
    Execute(&'plan Executable),
    Restore(&'plan BTreeMap<Name, (Contents, Running)>),
}

impl Review<'_> {
    const fn is_kept(self) -> bool { matches!(self, Self::Capture { .. } | Self::Execute(_)) }
}

pub type Apps = BTreeSet<Id<{ Kind::App }>>;

#[derive(derive_more::Debug)]
#[debug("Proposal {{ plan: {plan:?} }}")]
pub struct Proposal<'project> {
    plan: Plan,
    deployment: Option<Deployment<'project>>,
    opening: Option<Opening<'project>>,
    restored: Option<&'project BTreeMap<Name, (Contents, Running)>>,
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
    pub assignment: Assignment<'project>,
    pub builds: Builds<'project>,
    pub schemas: SchemaInputs,
    pub scope: zirbana_state::Scope,
    pub basis: BTreeMap<Address, Fingerprint>,
    pub key: SecretString,
    pub refusals: BTreeMap<Address, String>,
    pub images: HashMap<Reference, PinnedImage>,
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

fn unavailable_options(document: &Document, named: &Environment, instances: &[Instance<InstancePlacement<Candidates>>]) -> Vec<Refusal> {
    let root = &Site::from(&named.id);
    let hosted = instances.iter().filter(|instance| instance.placed.provider().is_some()).map(Instance::address).collect();
    let declared = document.declarations(Some(named)).into_iter().filter_map(|declaration| unavailable(&declaration, &hosted));
    let volumes = named.instances.iter().enumerate().filter(|(_, instance)| instance.volume.is_some());
    let volumes = volumes.map(|(index, _)| root.key("instances").index(index).key("volume").refuse("selecting a volume is unavailable"));
    let unstated = named.machines.iter().filter(|machine| !machine.uses_ssh());
    let unstated = unstated.map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"));
    let clustered = (named.scheduling == Scheduling::Cluster).then(|| root.key("scheduling").refuse("K3s deployment is unavailable"));
    unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(volumes).chain(clustered).collect()
}

fn resolved_images(
    discovered: HashMap<&Reference, Result<(PinnedImage, Vec<Platform>), RegistryError>>,
    users: &[(Address, &Reference)],
) -> (HashMap<Reference, PinnedImage>, BTreeMap<String, Vec<Arch>>, Vec<DeploymentError>) {
    let (found, failed): (Vec<_>, Vec<_>) = discovered.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map(|(reference, answer)| match answer {
        Ok((image, platforms)) => Either::Left(((reference.clone(), image), (reference.whole(), linux_architectures(&platforms)))),
        Err(error) => Either::Right((reference, Report::new(error).to_string())),
    });
    let (images, platforms) = found.into_iter().unzip();
    let failed = failed.iter().flat_map(|(reference, reason)| users.iter().filter(move |(_, image)| image == reference).map(move |(user, _)| unread(user.clone(), reason.as_str())));
    let failed = failed.collect();
    (images, platforms, failed)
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
    let mut candidates = placement(document, named, &stored.as_ref().ok().map_or_default(Snapshot::native))?;
    let selecting = Change { chosen: NEBTreeSet::try_from_set(chosen.iter().map(Address::from).collect()), removed: false };
    let selected = candidates.dependencies.select(&selecting, &Evidence::default())?;
    let concerns = |subject: &Subject| selecting.chosen.is_none() || works::concerns(&selected, false, named, subject);
    let missing = core::mem::take(&mut operator.missing).into_iter().filter(|refusal| concerns(&refusal.at.subject)).collect();

    let running = candidates.processes.iter().map(|placed| placed.process.app.clone()).collect::<BTreeSet<_>>();
    let sources =
        document.apps.iter().filter(|app| running.contains(&app.id)).filter_map(|app| if let Source::Image(image) = &app.source { Some((Address::from(&app.id), image.reference())) } else { None });
    let users = sources.chain(candidates.resources.containers.iter().map(|container| (Address::from(&container.id), &container.image))).map(|(user, image)| (user, image.clone())).collect::<Vec<_>>();
    let users = users.iter().map(|(user, image)| (user.clone(), image)).collect::<Vec<_>>();
    let registry = Client::new(operator.registries());
    let (mut inventory, discovered, access, (schemas, unread_schemas)) = tokio::join!(
        inventory(document, named, &candidates, &operator.accounts, bound, missing),
        registry.resolve_all(users.iter().map(|(_, image)| *image)),
        crate::apply::access(&operator, named, stored, bound),
        SchemaInputs::capture(&host.root, &candidates.resources.instances, bound)
    );
    let (images, platforms, unresolved) = resolved_images(discovered, &users);
    inventory.platforms = platforms;
    inventory.failures.extend(unread_schemas.into_iter().map(|(owner, error)| error.at(owner)).chain(unresolved));
    inventory.failures.extend(unavailable_options(document, named, &candidates.resources.instances).into_iter().map(DeploymentError::from));
    let (access, state) = inventory.settle(&named.id, access).unzip();
    let machines = inventory.observe(&operator, (named, &mut candidates), access.unwrap_or_default(), state.as_ref(), bound).await?;
    let assigned = inventory.assign(&candidates, (document, named, selecting.clone()), &users, (state.as_ref(), &machines), run.deadline()).await;
    if let Some(accepted) = &assigned {
        if selecting.chosen.is_some() {
            inventory.narrow(|subject| works::concerns(&accepted.selection, true, named, subject));
        }
        inventory.failures.extend(crate::ingress::unreachable(named, accepted).into_iter().map(|(subject, error)| error.at(subject)));
    }
    if let Some((accepted, state)) = assigned.as_ref().zip(state.as_ref()) {
        inventory.failures.extend(works::unusable(accepted, state, &operator.topology(named)));
        if review.is_kept() {
            inventory.rollout(&operator.project, accepted, &named.postgres, &machines, state, bound).await;
        }
        inventory.manage(&operator, (named, accepted), concerns, state, bound).await;
    }
    if let Some(state) = &state {
        inventory.renamed.clone_from(&state.moving);
        let undeclared = crate::retirement::resources::undeclared(state, named, |address| candidates.dependencies.declares(address));
        inventory.undeclared = undeclared.into_iter().map(|address| (address.clone(), Stays::of(state, &address))).collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.basis()));

    let repository = document.registry(named).map(AsRef::as_ref);
    let mut builds = Builds { registry, repository, backend: &document.backend, project: operator.project.clone(), sources: None, planned: BTreeMap::new(), restored: BTreeMap::new() };
    if let Some(accepted) = assigned.as_ref().filter(|_| !inventory.blocked()) {
        let apps = document.apps.iter().filter(|app| running.contains(&app.id) && !matches!(app.source, Source::Image(_)) && concerns(&Address::from(&app.id).into()));
        let restores = document.apps.iter().filter(|app| running.contains(&app.id));
        let failed = prepare_builds(&mut builds, &operator, (apps.collect(), restores), (accepted, &machines), review, bound).await;
        inventory.failures.extend(failed);
    }
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named(document, named, accepted, images.values(), inventory),
        None => Plan::unplaced(document, named, &candidates, images.values(), inventory),
    };
    plan.record_inputs(basis, &builds, &schemas);
    let nothing = |report, opening| Ok(Proposal { plan: report, deployment: None, opening, restored: None });
    let Some((state, basis)) = state.zip(basis) else { return nothing(plan, None) };
    if !plan.backup_unavailable() && plan.inventory().is_some_and(Inventory::excludes_operators) {
        return nothing(plan, Some(Opening { operator, named, apps: chosen.clone(), basis }));
    }
    let Some((placement, evidence)) = assigned.zip(plan.inventory().filter(|reviewed| !reviewed.blocked())) else { return nothing(plan, None) };

    let key = state.key().or_else(|| if let Review::Execute(saved) = review { Some(saved.key.clone()) } else { None }).unwrap_or_else(Snapshot::fresh_key);
    let works = works::read((&operator, named, host), &placement, (evidence, &images), (&builds, &schemas), (&state, &key)).await?;
    let contents = {
        let (mut keyed, digests) = (state.clone(), schemas.digests().collect::<Vec<_>>());
        keyed.keep_key(&key);
        let covered = document.apps.iter().filter(|app| placement.processes.iter().any(|placed| placed.process.app == app.id) && (chosen.is_empty() || chosen.contains(&app.id)));
        let contents = covered.map(|app| Ok((app.id.name().clone(), Contents::new(app, (named, &placement, &digests), (&builds, &operator.held.names), &mut keyed)?)));
        contents.collect::<Result<_, DeploymentError>>()?
    };
    let selection = placement.selection.clone();
    let assignment = Assignment { operator, named, apps: chosen.clone(), placement, machines, works, contents };
    let Proposed { graph, scope, refusals } = Planning::new(&assignment, evidence, &state)?.proposed()?;
    let parts = state.parts(&scope)?;
    if let Review::Execute(saved) = review {
        saved.compare(&graph, &parts, &state)?;
    }
    if review.is_kept() && !plan.partial() {
        plan.executable = Some(Box::new(Executable::capture((document, named, host), chosen, &graph, (&parts, &key)).await?));
    }
    plan.propose(selection, graph);
    Ok(Proposal { plan, deployment: Some(Deployment { assignment, builds, schemas, scope, basis: parts, key, refusals, images }), opening: None, restored: None })
}

async fn prepare_builds<'project>(
    builds: &mut Builds<'project>,
    operator: &Operator<'project>,
    (built, running): (Vec<&App>, impl Iterator<Item = &'project App>),
    (accepted, machines): (&Placement, &BTreeMap<Name, Reached>),
    review: Review<'_>,
    bound: NonZero<usize>,
) -> Vec<DeploymentError> {
    let hosts = |app: &App| {
        let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.keys()).map(Id::name).unique();
        on.map(|name| (name, machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|(docker, daemon, _)| (docker, &daemon.platform)))).collect::<Vec<_>>()
    };
    let recorded = if let Review::Restore(recorded) = review { recorded } else { &BTreeMap::new() };
    let mut failures = Vec::new();
    for (app, (contents, earlier)) in running.filter_map(|app| Some((app, recorded.get(app.id.name())?))) {
        let engines = if matches!(app.source, Source::Image(_)) { Vec::new() } else { hosts(app) };
        failures.extend(builds.restore(contents, engines, app.id.name(), &earlier.images).await.err().map(|error| error.at(&app.id)));
    }
    let engines = |app: &App| NEVec::try_from_vec(hosts(app).into_iter().map(|(_, engine)| engine).collect::<Option<Vec<_>>>()?);
    let built = built.into_iter().filter(|app| !recorded.contains_key(app.id.name())).map(|app| (app, engines(app))).collect();
    let host = Host { auth_config: operator.held.docker_auth_config.clone().or_else(|| operator.host.auth_config.clone()), ..operator.host.clone() };
    let reviewed = |app: &Name| if let Review::Execute(saved) = review { saved.capture_of(app) } else { None };
    let failed = Box::pin(builds.plan(&host, built, (reviewed, matches!(review, Review::Capture { saves: true })), bound)).await;
    failures.into_iter().chain(failed.into_iter().map(|(app, error)| error.at(Segment::App(app)))).collect()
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
