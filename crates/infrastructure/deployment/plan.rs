mod saved;
pub(crate) mod works;

use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use itertools::{Either, Itertools};
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::distribution::Reference;
use oci_spec::image::{Os, Platform};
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
use zirbana_placement::services::{Instance, NativeNames, ServicePlacement};
use zirbana_registry::platforms::linux_architectures;
use zirbana_registry::{Client, PinnedImage, platforms};
use zirbana_state::records::{Fingerprint, Revision};

use crate::accounts::requirements::Scope;
use crate::application::image::Builds;
use crate::apply::graph::{Assignment, Planning, Proposed};
use crate::development::{Lifetime, LocalEnvironment};
use crate::disclosure::Kept;
use crate::host::{Host, Run, SYSTEM};
use crate::inventory::supervision::supervised;
use crate::inventory::{Inventory, Observed, Reached, Stays, unread};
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
    pub async fn prepare(run: &Run, document: &'project Document, name: &Name, apps: &Apps, host: &'project Host) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        run.bounded(async || Box::pin(observe(run, document, named, apps, host, Review::Direct)).await).await
    }

    #[must_use]
    pub const fn report(&self) -> &Plan { &self.plan }

    pub(crate) async fn restoring(
        run: &Run,
        document: &'project Document,
        name: &Name,
        host: &'project Host,
        restored: &'project BTreeMap<Name, (Contents, Running)>,
        apps: &Apps,
    ) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        let proposal = run.bounded(async || Box::pin(observe(run, document, named, apps, host, Review::Restore(restored))).await).await?;
        Ok(Self { restored: Some(restored), ..proposal })
    }

    pub(crate) fn basis(&self) -> Option<&BTreeMap<Address, Fingerprint>> { self.deployment.as_ref().map(|deployment| &deployment.basis) }

    pub(crate) fn into_report(self) -> Plan { self.plan }

    pub async fn apply(self, run: &Run, promotion: Option<crate::rollout::Promotion>) -> Result<crate::rollout::Applied, DeploymentError> {
        let (Self { plan, deployment, .. }, promotion) = match self.opening {
            Some(opening) => {
                let promotion = crate::apply::admit_operators(run, &self.plan, &opening, promotion).await?;
                let Planner { operator: Operator { document, host, .. }, named, apps, .. } = opening.planner;
                let review = || self.restored.map_or(Review::Direct, Review::Restore);
                (run.bounded(async || Box::pin(observe(run, document, named, &apps, host, review())).await).await?, promotion)
            }
            None => (self, promotion),
        };
        match deployment {
            Some(deployment) => Box::pin(crate::apply::apply(run, plan, deployment, promotion)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }
}

pub(crate) struct Planner<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub bound: NonZero<usize>,
}

pub(crate) struct Artifacts<'project> {
    pub builds: Builds<'project>,
    pub images: HashMap<Reference, PinnedImage>,
    pub schemas: SchemaInputs,
}

pub(crate) struct Opening<'project> {
    pub planner: Planner<'project>,
    pub basis: Fingerprint,
}

pub(crate) struct Deployment<'project> {
    pub assignment: Assignment<'project>,
    pub artifacts: Artifacts<'project>,
    pub reviewed: Option<Revision>,
    pub scope: zirbana_state::Scope,
    pub basis: BTreeMap<Address, Fingerprint>,
    pub key: SecretString,
    pub refusals: BTreeMap<Address, String>,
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

pub(crate) fn platform(inventory: &Inventory, machine: &Name) -> Option<Platform> {
    let architecture = inventory.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
    Some(platforms::new(Os::Linux, architecture.clone(), None))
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

pub(crate) fn unselectable() -> DeploymentError {
    DeploymentError::Destination { name: LOCAL.to_owned(), reason: "local plans cover the services of every app. Name an environment to select apps".to_owned() }
}

async fn observe<'project>(
    run: &Run,
    document: &'project Document,
    named: &'project Environment,
    chosen: &Apps,
    host: &'project Host,
    review: Review<'_>,
) -> Result<Proposal<'project>, DeploymentError> {
    let mut operator = Operator::open(run, document, Some(named), host, Scope::deploy(&placement(document, named, &NativeNames::default())?)).await?;
    let (stored, missing) = (operator.state().await, core::mem::take(&mut operator.missing));
    let mut candidates = placement(document, named, &stored.as_ref().ok().map_or_default(Snapshot::native))?;
    let planner = Planner { operator, named, apps: chosen.clone(), bound: run.parallel };
    let selected = candidates.dependencies.select(&planner.selecting(), &Evidence::default())?;
    let concerns = |subject: &Subject| planner.is_whole() || works::concerns(&selected, false, named, subject);
    let (mut inventory, mut artifacts, Observed { machines, state, majors }) =  planner.survey(&candidates, stored, missing.into_iter().filter(|refusal| concerns(&refusal.at.subject)).collect(), review).await?;
    iter::zip(&mut candidates.resources.instances, majors).for_each(|(instance, major)| instance.placed.major = major);
    let assigned = inventory.assign(&planner, &candidates, state.as_ref(), &machines, run.deadline()).await;
    if let Some((accepted, state)) = assigned.as_ref().zip(state.as_ref()) {
        let reviewing = inventory.rollout(&planner, accepted, &machines, &artifacts.schemas, state);
        let ((), supervised) = tokio::join!(reviewing, supervised(&planner, accepted, &machines, state));
        inventory.supervise(supervised);
        inventory.manage(&planner, accepted, concerns, state).await;
    }
    if let Some(state) = &state {
        inventory.renamed.clone_from(&state.moving);
        let undeclared = crate::retirement::resources::undeclared(state, named, |address| crate::ingress::declares(&candidates, address));
        let awaited = inventory.awaited.iter().map(|name| (state.services.address(name), Stays::Awaited));
        inventory.undeclared = undeclared.into_iter().map(|address| (address.clone(), Stays::of(state, &address))).chain(awaited).collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.basis()));
    if let Some(accepted) = assigned.as_ref().filter(|_| !inventory.blocked()) {
        let built = document.apps.iter().filter(|app| accepted.processes.iter().any(|placed| placed.process.app == app.id) && concerns(&Address::from(&app.id).into()));
        let failed = planner.build(&mut artifacts.builds, built.collect(), accepted, &inventory, &machines, review).await;
        inventory.failures.extend(failed);
    }
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named(document, named, accepted, artifacts.images.values(), inventory),
        None => Plan::unplaced(document, named, &candidates, artifacts.images.values(), inventory),
    };
    plan.record_inputs(basis, &artifacts.builds, &artifacts.schemas);
    let nothing = |report, opening| Ok(Proposal { plan: report, deployment: None, opening, restored: None });
    let Some((state, basis)) = state.zip(basis) else { return nothing(plan, None) };
    if !plan.backup_unavailable() && plan.inventory().is_some_and(Inventory::excludes_operators) {
        return nothing(plan, Some(Opening { planner, basis }));
    }
    match assigned.zip(plan.inventory().filter(|reviewed| !reviewed.blocked())) {
        Some((placement, _)) => planner.propose(plan, artifacts, placement, machines, &state, review).await,
        None => nothing(plan, None),
    }
}

impl<'project> Planner<'project> {
    pub(crate) const fn is_whole(&self) -> bool { self.apps.is_empty() }

    pub(crate) fn selecting(&self) -> Change { Change { chosen: NEBTreeSet::try_from_set(self.apps.iter().map(Address::from).collect()), removed: false } }

    // --- [EVIDENCE]

    pub(crate) fn images<'placed>(&'placed self, candidates: &'placed Placement<Candidates, Candidates>) -> Vec<(Address, &'placed Reference)> {
        let runs = candidates.processes.iter().map(|run| (&run.process.app, Address::from(&run.process)));
        let runs = runs.filter_map(|(id, process)| match &self.operator.document.apps.iter().find(|app| app.id == *id)?.source {
            Source::Image(image) => Some((process, image.reference())),
            Source::Base(_) | Source::Files(_) => None,
        });
        runs.chain(candidates.resources.containers.iter().map(|container| (Address::from(&container.id), &container.image))).collect()
    }

    fn unavailable(&self, candidates: &Placement<Candidates, Candidates>) -> Vec<Refusal> {
        let (root, instances) = (&Site::from(&self.named.id), &candidates.resources.instances);
        let hosted = instances.iter().filter(|instance| instance.placed.provider().is_some()).map(Instance::address).collect();
        let declared = self.operator.document.declarations(Some(self.named)).into_iter().filter_map(|declaration| unavailable(&declaration, &hosted));
        let volumes = self.named.instances.iter().enumerate().filter(|(_, instance)| instance.volume.is_some());
        let volumes = volumes.map(|(index, _)| root.key("instances").index(index).key("volume").refuse("selecting a volume is unavailable"));
        let unstated = self.named.machines.iter().filter(|machine| !machine.uses_ssh());
        let unstated = unstated.map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"));
        let clustered = (self.named.scheduling == Scheduling::Cluster).then(|| root.key("scheduling").refuse("K3s deployment is unavailable"));
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(volumes).chain(clustered).collect()
    }

    async fn survey(
        &self,
        candidates: &Placement<Candidates, Candidates>,
        stored: Result<Snapshot, DeploymentError>,
        missing: Vec<Refusal>,
        review: Review<'_>,
    ) -> Result<(Inventory, Artifacts<'project>, Observed), DeploymentError> {
        let (operator, document, users) = (&self.operator, self.operator.document, self.images(candidates));
        let registry = Client::new(operator.registries());
        let applied = if let (Review::Restore(_), Ok(state)) = (review, &stored) { Some(SchemaInputs::applied(&candidates.resources.instances, state)) } else { None };
        let schemas = async {
            match applied {
                Some(applied) => (applied, Vec::new()),
                None => SchemaInputs::capture(&operator.host.root, &candidates.resources.instances, self.bound).await,
            }
        };
        let (observed, discovered, (schemas, unread_schemas)) =
            tokio::join!(Box::pin(Inventory::observe(self, candidates, missing, stored)), registry.resolve_all(users.iter().map(|(_, image)| *image)), schemas);
        let (mut inventory, observed) = observed?;
        let (found, failed): (Vec<_>, Vec<_>) = discovered.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map(|(reference, answer)| match answer {
            Ok((image, platforms)) => Either::Left(((reference.clone(), image), (reference.whole(), linux_architectures(&platforms)))),
            Err(error) => Either::Right((reference, Report::new(error).to_string())),
        });
        let (images, platforms) = found.into_iter().unzip();
        let owner = |user: &Address| if user.kind() == Kind::Process { user.parent() } else { None }.unwrap_or_else(|| user.clone());
        let unresolved = failed
            .iter()
            .flat_map(|(reference, reason)| users.iter().filter(move |(_, image)| image == reference).map(|(user, _)| owner(user)).unique().map(move |user| unread(user, reason.as_str())));
        let unavailable = self.unavailable(candidates).into_iter().map(DeploymentError::from);
        inventory.failures.extend(unread_schemas.into_iter().map(|(share, error)| error.at(share)).chain(unresolved).chain(unavailable));
        inventory.platforms = platforms;
        let (repository, project) = (document.registry(self.named).map(AsRef::as_ref), operator.project.clone());
        let builds = Builds { registry, repository, backend: &document.backend, project, sources: None, planned: BTreeMap::new(), restored: BTreeMap::new() };
        Ok((inventory, Artifacts { builds, images, schemas }, observed))
    }

    // --- [ARTIFACTS]

    async fn build(&self, builds: &mut Builds<'project>, apps: Vec<&App>, accepted: &Placement, inventory: &Inventory, machines: &BTreeMap<Name, Reached>, review: Review<'_>) -> Vec<DeploymentError> {
        let (operator, is_image) = (&self.operator, |app: &App| matches!(app.source, Source::Image(_)));
        let engine = |name: &Name| machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|(docker, daemon, _)| (docker, &daemon.platform));
        let hosts = |app: &App| {
            let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.keys()).map(Id::name).unique();
            on.map(|name| (name, engine(name))).collect::<Vec<_>>()
        };
        let recorded = if let Review::Restore(recorded) = review { recorded } else { &BTreeMap::new() };
        let (restored, built): (Vec<_>, Vec<_>) = apps.into_iter().partition_map(|app| recorded.get(app.id.name()).map_or(Either::Right(app), |held| Either::Left((app, held))));
        let mut failures = Vec::new();
        for (app, (contents, earlier)) in restored {
            let engines = if is_image(app) { Vec::new() } else { hosts(app) };
            failures.extend(builds.restore(contents, engines, app.id.name(), &earlier.images).await.err().map(|error| error.at(&app.id)));
        }
        let built = built.into_iter().filter(|app| !is_image(app)).map(|app| {
            let on = hosts(app);
            let platforms = on.iter().map(|&(name, held)| held.map_or_else(|| platform(inventory, name), |(_, platform)| Some(platform.clone()))).collect::<Option<Vec<_>>>();
            (app, platforms.and_then(NEVec::try_from_vec), on.iter().find_map(|&(_, held)| held).or_else(|| machines.keys().find_map(engine)))
        });
        let host = Host { auth_config: operator.held.docker_auth_config.clone().or_else(|| operator.host.auth_config.clone()), ..operator.host.clone() };
        let reviewed = |app: &Name| if let Review::Execute(saved) = review { saved.capture_of(app) } else { None };
        let failed = Box::pin(builds.plan(&host, built.collect(), (reviewed, matches!(review, Review::Capture { saves: true })), self.bound)).await;
        failures.into_iter().chain(failed.into_iter().map(|(app, error)| error.at(Segment::App(app)))).collect()
    }

    // --- [CHANGES]

    fn contents(&self, placement: &Placement, artifacts: &Artifacts<'_>, state: &Snapshot, key: &SecretString) -> Result<BTreeMap<Name, Contents>, DeploymentError> {
        let (mut keyed, digests) = (state.clone(), artifacts.schemas.digests().collect::<Vec<_>>());
        keyed.keep_key(key);
        let is_covered = |app: &&App| placement.processes.iter().any(|placed| placed.process.app == app.id) && (self.is_whole() || self.apps.contains(&app.id));
        let covered = self.operator.document.apps.iter().filter(is_covered);
        let contents = covered.map(|app| Ok((app.id.name().clone(), Contents::new(app, self.named, placement, &digests, &artifacts.builds, &self.operator.held.names, &mut keyed)?)));
        contents.collect()
    }

    async fn propose(
        self,
        mut plan: Plan,
        artifacts: Artifacts<'project>,
        placement: Placement,
        machines: BTreeMap<Name, Reached>,
        state: &Snapshot,
        review: Review<'_>,
    ) -> Result<Proposal<'project>, DeploymentError> {
        let evidence = plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: self.named.id.name().clone() })?;
        let reviewed = if let Review::Execute(saved) = review { Some(saved) } else { None };
        let key = state.key().or_else(|| reviewed?.key.clone()).unwrap_or_else(Snapshot::fresh_key);
        let works = works::read(&self, &placement, evidence, &artifacts, state, &key).await?;
        let (contents, selection) = (self.contents(&placement, &artifacts, state, &key)?, placement.selection.clone());
        let assignment = Assignment { planner: self, placement, machines, works, contents };
        let Proposed { graph, scope, refusals } = Planning::new(&assignment, evidence, state)?.proposed()?;
        let scope = if assignment.is_whole() && matches!(review, Review::Restore(_)) { crate::rollback::scope(&graph) } else { scope };
        let basis = state.parts(&scope)?;
        reviewed.map_or(Ok(()), |saved| saved.compare(&graph, &basis, state))?;
        if matches!(review, Review::Capture { saves: true }) && !plan.partial() {
            plan.executable = Some(Kept(Box::new(Executable::capture(&assignment, &graph, &basis, state.key().is_none().then(|| key.clone())).await?)));
        }
        plan.propose(selection, graph);
        Ok(Proposal { plan, deployment: Some(Deployment { assignment, artifacts, reviewed: reviewed.map(|saved| saved.revision), scope, basis, key, refusals }), opening: None, restored: None })
    }
}

pub async fn inspect(run: &Run, document: &Document, environment: &Target, apps: &Apps, host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local if !apps.is_empty() => Err(unselectable()),
        Target::Local => run.bounded(async || Box::pin(LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await?.inspect()).await).await,
        Target::Named(name) => {
            let named = self::environment(document, name)?;
            Ok(run.bounded(async || Box::pin(observe(run, document, named, apps, host, Review::Capture { saves })).await).await?.plan)
        }
    }
}
