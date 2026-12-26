use core::{iter, num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use itertools::{Either, Itertools};
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::distribution::Reference;
use oci_spec::image::{Os, Platform};
use schemars::JsonSchema;
use secrecy::SecretString;
use serde_with::DeserializeFromStr;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::project::{Declaration, Document};
use zirbana::reference::{Address, Id, Kind, LOCAL, Origin, Segment};
use zirbana::route::Ingress;
use zirbana::{app::App, app::source::Source, environment::Environment};
use zirbana::{machine::Reach, names::Name};
use zirbana_placement::placement::{Intent, Placement, placed};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::services::{Instance, NativeNames, ServicePlacement};
use zirbana_placement::{scheduling::Evidence, selection::Change};
use zirbana_registry::{PinnedImage, platforms, platforms::linux_architectures};
use zirbana_state::records::{Fingerprint, Revision};

use crate::apply::graph::{Assignment, Planning, Proposed};
use crate::development::{Lifetime, LocalEnvironment};
use crate::disclosure::Kept;
use crate::host::{Host, Run, SYSTEM};
use crate::inventory::supervision::supervised;
use crate::inventory::{Inventory, Observed, Reached, Stays, unread};
use crate::operator::Operator;
use crate::release::{Contents, Running};
use crate::report::Plan;
use crate::rollout::{Applied, Promotion};
use crate::{DeploymentError, hosted, services::postgres::schemas::SchemaInputs, state::Snapshot};
use crate::{accounts::requirements::Scope, application::image::Builds};

// --- [MODULES] -------------------------------------------------------------------------

mod executable;
pub(crate) mod resources;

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
pub(crate) enum Review<'plan> {
    Direct,
    Capture,
    Execute(&'plan Executable),
}

impl<'plan> Review<'plan> {
    pub(crate) const fn saved(self) -> Option<&'plan Executable> { if let Self::Execute(saved) = self { Some(saved) } else { None } }
}

pub type Apps = BTreeSet<Id<{ Kind::App }>>;

#[derive(derive_more::Debug)]
#[debug("Proposal {{ plan: {plan:?} }}")]
pub struct Proposal<'project> {
    plan: Plan,
    deployment: Option<Deployment<'project>>,
    opening: Option<Opening<'project>>,
}

impl<'project> Proposal<'project> {
    pub async fn prepare(run: &Run, document: &'project Document, name: &Name, apps: &Apps, host: &'project Host) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        run.observing(async || Box::pin(observe(run, document, named, (apps, None), host, Review::Direct)).await).await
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
        review: Review<'project>,
    ) -> Result<Self, DeploymentError> {
        let named = environment(document, name)?;
        run.observing(async || Box::pin(observe(run, document, named, (apps, Some(restored)), host, review)).await).await
    }

    pub(crate) fn into_report(self) -> Plan { self.plan }

    async fn admitted(self, run: &Run, promotion: Option<Promotion>) -> Result<(Self, Option<Promotion>), DeploymentError> {
        match self.opening {
            Some(opening) => {
                let promotion = crate::apply::admit_operators(run, &self.plan, &opening, promotion).await?;
                let Planner { operator: Operator { document, host, .. }, named, apps, restored, review, .. } = opening.planner;
                Ok((run.observing(async || Box::pin(observe(run, document, named, (&apps, restored), host, review)).await).await?, promotion))
            }
            None => Ok((self, promotion)),
        }
    }

    pub async fn apply(self, run: &Run, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
        let (Self { plan, deployment, .. }, promotion) = Box::pin(self.admitted(run, promotion)).await?;
        match deployment {
            Some(deployment) => Box::pin(crate::apply::apply(run, plan, deployment, promotion)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }

    pub(crate) async fn apply_resolved(self, run: &Run, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
        let (proposal, promotion) = Box::pin(self.admitted(run, promotion)).await?;
        if proposal.plan.is_partial() { Err(DeploymentError::PartialPlan(Box::new(proposal.plan))) } else { Box::pin(proposal.apply(run, promotion)).await }
    }
}

pub(crate) struct Planner<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub restored: Option<&'project BTreeMap<Name, (Contents, Running)>>,
    pub bound: NonZero<usize>,
    pub review: Review<'project>,
}

pub(crate) struct Artifacts<'project> {
    pub builds: Builds<'project>,
    pub images: HashMap<Reference, PinnedImage>,
    pub schemas: SchemaInputs,
}

pub(crate) struct Opening<'project> {
    pub planner: Planner<'project>,
    pub ingress: Option<&'project Ingress>,
    pub state: Snapshot,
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

pub(crate) fn placement(document: &Document, named: &Environment, native: &NativeNames) -> Result<Intent, DeploymentError> {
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
        (Kind::Tunnel, Origin::Existing(_)) => "a tunnel serves the routes the engine writes to it, which changes it. `adopt` takes it over",
        (Kind::Container, Origin::Existing(_) | Origin::Adopt(_)) => "Docker fixes the labels and settings of a container when it creates it, so nothing can take over one made elsewhere",
        (Kind::Daemon, Origin::Existing(_) | Origin::Adopt(_)) => "a service manager records no owner of a unit, so nothing can tell one made elsewhere from another tool's",
        (Kind::Instance, Origin::Existing(_) | Origin::Adopt(_)) if !hosted.contains(address) =>
            "a self-hosted server runs in a container, and Docker cannot hand over one made elsewhere. Name a hosted server",
        (Kind::Network | Kind::Subnet | Kind::Gateway, origin) if origin.mark().is_some() =>
            "`mark` takes back no network. Under the former names of backend, environment and network, the engine finds the ones it made without `adopt`",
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
    (chosen, restored): (&Apps, Option<&'project BTreeMap<Name, (Contents, Running)>>),
    host: &'project Host,
    review: Review<'project>,
) -> Result<Proposal<'project>, DeploymentError> {
    let mut operator = Operator::open(run, document, Some(named), host, Scope::deploy(&placement(document, named, &NativeNames::default())?.resources.instances)).await?;
    let (stored, missing) = (operator.state().await, core::mem::take(&mut operator.missing));
    if let Some((saved, state)) = review.saved().zip(stored.as_ref().ok()) {
        saved.admit(document, host, state).await?;
    }
    let mut candidates = placement(document, named, &stored.as_ref().ok().map_or_default(Snapshot::native))?;
    let planner = Planner { operator, named, apps: chosen.clone(), restored, bound: run.parallel, review };
    let selected = candidates.dependencies.select(&planner.selecting(), &Evidence::default())?;
    let concerns = |subject: &Subject| planner.is_whole() || resources::includes_subject(&selected, false, named, subject);
    let (mut inventory, mut artifacts, Observed { machines, state, majors }) =
        planner.survey(&candidates, stored, missing.into_iter().filter(|refusal| concerns(&refusal.at.subject)).collect()).await?;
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
        let leaving = planner.operator.topology(named).obsolete(state);
        let undeclared = undeclared.into_iter().filter(|address| !leaving.contains(address));
        let awaited = inventory.awaited.iter().map(|name| (state.services.address(name), Stays::Awaited));
        let former = state.former(named).map(|machine| ((&machine.id).into(), Stays::Former));
        let departed = state.departed(named).map(|machine| (machine, Stays::Read)).chain(former);
        inventory.undeclared = undeclared.map(|address| (address.clone(), Stays::of(state, &address))).chain(departed).chain(awaited).collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.basis()));
    if let Some(accepted) = assigned.as_ref().filter(|_| !inventory.is_blocked()) {
        let built = document.apps.iter().filter(|app| accepted.processes.iter().any(|placed| placed.process.app == app.id) && concerns(&Address::from(&app.id).into()));
        let failed = planner.build(&mut artifacts.builds, built.collect(), accepted, &inventory, &machines).await;
        inventory.failures.extend(failed);
    }
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named(document, named, accepted, artifacts.images.values(), inventory),
        None => Plan::unplaced(document, named, &candidates, artifacts.images.values(), inventory),
    };
    plan.record_inputs(basis, &artifacts.builds, &artifacts.schemas);
    let nothing = |report, opening| Ok(Proposal { plan: report, deployment: None, opening });
    let Some(state) = state.filter(|_| basis.is_some()) else { return nothing(plan, None) };
    if !plan.backup_unavailable() && plan.inventory().is_some_and(Inventory::excludes_operators) {
        review.saved().map_or(Ok(()), |saved| saved.compare(None, &state))?;
        return nothing(plan, Some(Opening { planner, ingress: named.public_ingress(&candidates.routes), state }));
    }
    match assigned.zip(plan.inventory().filter(|reviewed| !reviewed.is_blocked())) {
        Some((placement, _)) => planner.propose(plan, artifacts, placement, machines, &state).await,
        None => nothing(plan, None),
    }
}

impl<'project> Planner<'project> {
    pub(crate) const fn is_whole(&self) -> bool { self.apps.is_empty() }

    pub(crate) fn selecting(&self) -> Change { Change { chosen: NEBTreeSet::try_from_set(self.apps.iter().map(Address::from).collect()), removed: false } }

    // --- [EVIDENCE]

    pub(crate) fn images<'placed>(&'placed self, candidates: &'placed Intent) -> Vec<(Address, &'placed Reference)> {
        let runs = candidates.processes.iter().map(|run| (&run.process.app, Address::from(&run.process)));
        let runs = runs.filter_map(|(id, process)| match &self.operator.document.apps.iter().find(|app| app.id == *id)?.source {
            Source::Image(image) => Some((process, &image.reference.reference)),
            Source::Base(_) | Source::Files(_) => None,
        });
        runs.chain(candidates.resources.containers.iter().map(|container| (Address::from(&container.id), container.image.as_ref()))).collect()
    }

    fn unavailable(&self, candidates: &Intent) -> Vec<Refusal> {
        let instances = &candidates.resources.instances;
        let hosted = instances.iter().filter(|instance| instance.placed.provider().is_some()).map(Instance::address).collect();
        let declared = self.operator.document.declarations(Some(self.named)).into_iter().filter_map(|declaration| {
            let refused = unavailable(&declaration, &hosted)?;
            Some(if declaration.address.kind() == Kind::Container { Refusal { at: declaration.address.into(), ..refused } } else { refused })
        });
        let unstated = self.named.machines.iter().filter(|machine| machine.reach() == Reach::Priced);
        let unstated = unstated.map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"));
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).collect()
    }

    async fn survey(&self, candidates: &Intent, stored: Result<Snapshot, DeploymentError>, missing: Vec<Refusal>) -> Result<(Inventory, Artifacts<'project>, Observed), DeploymentError> {
        let (operator, document, users) = (&self.operator, self.operator.document, self.images(candidates));
        let registry = operator.registry()?;
        let applied = self.restored.and(stored.as_ref().ok()).map(|state| SchemaInputs::applied(&candidates.resources.instances, state));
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
        let builds = Builds { registry, repository, document, project, sources: None, planned: BTreeMap::new(), restored: BTreeMap::new() };
        Ok((inventory, Artifacts { builds, images, schemas }, observed))
    }

    // --- [ARTIFACTS]

    async fn build(&self, builds: &mut Builds<'project>, apps: Vec<&App>, accepted: &Placement, inventory: &Inventory, machines: &BTreeMap<Name, Reached>) -> Vec<DeploymentError> {
        let (operator, review, is_image) = (&self.operator, self.review, |app: &App| matches!(app.source, Source::Image(_)));
        let engine = |name: &Name| machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|(docker, daemon, _)| (docker, &daemon.platform));
        let hosts = |app: &App| {
            let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.keys()).map(Id::name).unique();
            on.map(|name| (name, engine(name))).collect::<Vec<_>>()
        };
        let recorded = |app: &App| self.restored?.get(app.id.name());
        let (restored, built): (Vec<_>, Vec<_>) = apps.into_iter().partition_map(|app| recorded(app).map_or(Either::Right(app), |held| Either::Left((app, held))));
        let restored = restored.into_iter().map(|(app, held)| (app.id.name(), held, if is_image(app) { Vec::new() } else { hosts(app) }));
        let unrestored = Box::pin(builds.restore(restored, |machine| platform(inventory, machine))).await;
        let captured = |app: &Name| review.saved()?.capture_of(app);
        let is_captured = |app: &App| review.saved().is_none() || captured(app.id.name()).is_some();
        let built = built.into_iter().filter(|app| !is_image(app)).map(|app| {
            let on = hosts(app);
            let platforms = on.iter().map(|&(name, held)| held.map_or_else(|| platform(inventory, name), |(_, platform)| Some(platform.clone()))).collect::<Option<Vec<_>>>();
            (app, platforms.filter(|_| is_captured(app)).and_then(NEVec::try_from_vec), on.iter().find_map(|&(_, held)| held).or_else(|| machines.keys().find_map(engine)))
        });
        let host = Host { auth_config: operator.held.docker_auth_config.clone().or_else(|| operator.host.auth_config.clone()), ..operator.host.clone() };
        let failed = Box::pin(builds.plan(&host, built.collect(), (captured, matches!(review, Review::Capture)), self.bound)).await;
        unrestored.into_iter().chain(failed).map(|(app, error)| error.at(Segment::App(app))).collect()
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

    async fn propose(self, mut plan: Plan, artifacts: Artifacts<'project>, placement: Placement, machines: BTreeMap<Name, Reached>, state: &Snapshot) -> Result<Proposal<'project>, DeploymentError> {
        let review = self.review;
        let evidence = plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: self.named.id.name().clone() })?;
        let key = state.key().or_else(|| review.saved()?.key.clone()).unwrap_or_else(Snapshot::fresh_key);
        let specifications = resources::specifications(&self, &placement, evidence, &artifacts, state, &key).await?;
        let (contents, selection) = (self.contents(&placement, &artifacts, state, &key)?, placement.selection.clone());
        let assignment = Assignment { planner: self, placement, machines, specifications, contents };
        let Proposed { graph, scope, refusals } = Planning::new(&assignment, evidence, state)?.proposed()?;
        let scope = if assignment.is_whole() && assignment.restored.is_some() { crate::rollback::scope(&graph) } else { scope };
        let basis = state.parts(&scope)?;
        match review {
            Review::Execute(saved) if !plan.is_partial() => saved.compare(Some(&graph), state)?,
            Review::Capture if !plan.is_partial() => plan.executable = Some(Kept(Box::new(Executable::capture(&assignment, &graph, (&scope, &basis), state, key.clone()).await?))),
            Review::Direct | Review::Capture | Review::Execute(_) => (),
        }
        plan.propose(selection, graph);
        Ok(Proposal { plan, deployment: Some(Deployment { assignment, artifacts, reviewed: review.saved().map(|saved| saved.revision), scope, basis, key, refusals }), opening: None })
    }
}

pub async fn inspect(run: &Run, document: &Document, environment: &Target, apps: &Apps, host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local if !apps.is_empty() => Err(unselectable()),
        Target::Local => run.bounded(async || Box::pin(LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await?.inspect()).await).await,
        Target::Named(name) => {
            let (named, review) = (self::environment(document, name)?, if saves { Review::Capture } else { Review::Direct });
            Ok(run.observing(async || Box::pin(observe(run, document, named, (apps, None), host, review)).await).await?.plan)
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use executable::Executable;
