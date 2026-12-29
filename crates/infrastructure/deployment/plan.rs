use core::{iter, num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use futures::future::OptionFuture;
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
use zirbana::route::{Addressed, Ingress};
use zirbana::{app::App, app::source::Source, environment::Environment};
use zirbana::{machine::Reach, names::Name};
use zirbana_placement::placement::{Intent, Placement, placed};
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Instance, NativeNames, ServicePlacement};
use zirbana_registry::{AuthConfig, PinnedImage, platforms, platforms::linux_architectures};
use zirbana_state::records::{Fingerprint, Revision};

use crate::accounts::requirements::Missing;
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
use crate::rollout::{Applied, Promotion};
use crate::{DeploymentError, hosted, services::postgres::schemas::SchemaInputs, state::Snapshot};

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
    Drift,
    Capture,
    Delivery(Option<&'plan SecretString>),
    Execute(&'plan Executable),
    Recovery(&'plan BTreeSet<Address>),
    Rotation(&'plan BTreeSet<Address>),
}

impl<'plan> Review<'plan> {
    pub(crate) const fn saved(self) -> Option<&'plan Executable> { if let Self::Execute(saved) = self { Some(saved) } else { None } }

    pub(crate) const fn recovery(self) -> Option<&'plan BTreeSet<Address>> {
        match self {
            Self::Recovery(owners) | Self::Rotation(owners) => Some(owners),
            _ => None,
        }
    }

    async fn proposal(
        self,
        run: &Run,
        document: &'plan Document,
        name: &Name,
        (apps, restored): (Apps, Option<&'plan BTreeMap<Name, (Contents, Running)>>),
        host: &'plan Host,
    ) -> Result<Proposal<'plan>, DeploymentError> {
        let named = environment(document, name)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let planner = Planner { operator, named, apps, restored, bound: run.parallel, review: self };
        run.observing(async || Box::pin(observe(run, planner)).await).await
    }
}

pub type Apps = BTreeSet<Id<{ Kind::App }>>;

#[derive(derive_more::Debug)]
#[debug("Proposal {{ plan: {plan:?} }}")]
pub struct Proposal<'project> {
    plan: Plan,
    state: Planned<'project>,
}

enum Planned<'project> {
    Blocked,
    Opening(Box<Opening<'project>>),
    Ready(Box<Deployment<'project>>),
}

enum Application {
    Available,
    Complete,
    Repair(Revision),
}

impl<'project> Proposal<'project> {
    pub async fn prepare(run: &Run, document: &'project Document, name: &Name, apps: &Apps, host: &'project Host) -> Result<Self, DeploymentError> {
        Self::planned(run, document, name, apps, host, Review::Direct).await
    }

    pub(crate) async fn planned(run: &Run, document: &'project Document, name: &Name, apps: &Apps, host: &'project Host, review: Review<'project>) -> Result<Self, DeploymentError> {
        review.proposal(run, document, name, (apps.clone(), None), host).await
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
        review.proposal(run, document, name, (apps.clone(), Some(restored)), host).await
    }

    pub(crate) fn into_report(self) -> Plan { self.plan }

    async fn admitted(self, run: &Run, promotion: Option<Promotion>) -> Result<(Self, Option<Promotion>), DeploymentError> {
        match self.state {
            Planned::Opening(opening) => {
                let promotion = crate::apply::admit_operators(run, &self.plan, &opening, promotion).await?;
                let Planner { operator: Operator { document, host, .. }, named, apps, restored, review, .. } = opening.planner;
                Ok((review.proposal(run, document, named.id.name(), (apps, restored), host).await?, promotion))
            }
            Planned::Ready(_) | Planned::Blocked => Ok((self, promotion)),
        }
    }

    pub async fn apply(self, run: &Run) -> Result<Applied, DeploymentError> { self.release(run, None, Application::Available).await }

    pub(crate) async fn apply_resolved(self, run: &Run, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> { self.release(run, promotion, Application::Complete).await }

    pub(crate) async fn repair(self, run: &Run, revision: Revision, basis: Fingerprint) -> Result<Applied, DeploymentError> {
        let promotion = Some(Promotion { source: None, restores: None, expected: Some(basis), .. });
        self.release(run, promotion, Application::Repair(revision)).await
    }

    async fn release(self, run: &Run, promotion: Option<Promotion>, mode: Application) -> Result<Applied, DeploymentError> {
        let (Self { plan, state }, promotion) = Box::pin(self.admitted(run, promotion)).await?;
        let revision = match mode {
            Application::Available | Application::Complete => None,
            Application::Repair(revision) => Some(revision),
        };
        match state {
            Planned::Ready(deployment) if matches!(mode, Application::Available) || !plan.is_partial() =>
                Box::pin(crate::apply::apply(run, plan, Deployment { reviewed: revision.or(deployment.reviewed), ..*deployment }, promotion)).await,
            Planned::Ready(_) | Planned::Opening(_) | Planned::Blocked => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }

    pub(crate) async fn apply_claimed(self, run: &Run, claim: &crate::state::Claim) -> Result<Applied, DeploymentError> {
        let Self { plan, state } = self;
        match state {
            Planned::Ready(deployment) if !plan.is_partial() || matches!(deployment.assignment.review, Review::Recovery(_)) =>
                Box::pin(crate::apply::apply_claimed(run, plan, *deployment, claim)).await,
            Planned::Ready(_) | Planned::Opening(_) | Planned::Blocked => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }
}

pub(crate) struct Artifacts<'project> {
    pub recovered: Option<Box<Snapshot>>,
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

pub(crate) struct Planner<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub restored: Option<&'project BTreeMap<Name, (Contents, Running)>>,
    pub bound: NonZero<usize>,
    pub review: Review<'project>,
}

impl<'project> Planner<'project> {
    pub(crate) const fn is_whole(&self) -> bool { self.apps.is_empty() && self.review.recovery().is_none() }

    pub(crate) fn selecting(&self) -> Change {
        let chosen = self.review.recovery().map_or_else(
            || self.apps.iter().map(Address::from).collect(),
            |owners| owners.iter().filter(|owner| matches!(owner.kind(), Kind::App | Kind::Container | Kind::Daemon)).cloned().collect(),
        );
        Change { chosen: NEBTreeSet::try_from_set(chosen), removed: false }
    }

    pub(crate) fn deployed(&self, placement: &Placement) -> impl Iterator<Item = &'project App> {
        let placed = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        self.operator.document.apps.iter().filter(move |app| placed.contains(&app.id) && self.includes(placement, &Address::from(&app.id)))
    }

    fn include_dependencies(&mut self, placement: &Placement) -> Result<(), DeploymentError> {
        if self.apps.is_empty() || self.review.recovery().is_some() {
            return Ok(());
        }
        let additional = self.deployed(placement).map(|app| &app.id).filter(|id| !self.apps.contains(*id)).collect::<Vec<_>>();
        match additional.first().copied() {
            Some(app) if self.review.saved().is_some() => Err(DeploymentError::Stale { environment: self.named.id.name().clone(), reason: format!("{app} now needs to be deployed") }),
            Some(app) if self.restored.is_some() => Err(Site::from(app).refuse("must be running before a rollback of its caller can leave it unchanged").into()),
            _ => {
                self.apps.extend(additional.into_iter().cloned());
                Ok(())
            }
        }
    }

    // --- [EVIDENCE]

    pub(crate) fn images<'placed>(&'placed self, candidates: &'placed Intent) -> impl Iterator<Item = (Address, &'placed Reference)> {
        let runs = candidates.processes.iter().map(|run| (&run.process.app, Address::from(&run.process)));
        let runs = runs.filter_map(move |(id, process)| match &self.operator.document.app(id.name())?.source {
            Source::Image(image) => Some((process, &image.reference.reference)),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => None,
        });
        runs.chain(candidates.resources.containers.iter().map(|container| (Address::from(&container.id), container.image.as_ref())))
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
        let values = crate::values::Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names };
        let programs = crate::values::programs(values.document, values.environment);
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(values.unavailable(programs)).collect()
    }

    async fn survey(
        &self,
        candidates: &Intent,
        stored: Result<Snapshot, DeploymentError>,
        missing: Vec<Missing>,
        concerns: impl Fn(&Subject) -> bool,
    ) -> Result<(Inventory, Artifacts<'project>, Observed), DeploymentError> {
        let (operator, document) = (&self.operator, self.operator.document);
        let includes = |owner: &Address| concerns(&Subject::Declared(owner.clone()));
        let users = self.images(candidates).filter(|(owner, _)| includes(owner)).collect::<Vec<_>>();
        let registry = operator.registry()?;
        let instances = &candidates.resources.instances;
        let applied = stored.as_ref().ok().filter(|_| self.restored.is_some() || matches!(self.review, Review::Recovery(_))).map(|state| SchemaInputs::applied(instances, state, includes));
        let schemas = async {
            match applied {
                Some(applied) => (applied, Vec::new()),
                None => SchemaInputs::capture(operator.host, instances, self.bound, includes).await,
            }
        };
        let (observed, mut discovered, (schemas, unread_schemas)) =
            tokio::join!(Box::pin(Inventory::observe(self, candidates, missing, stored, &concerns)), registry.resolve_all(users.iter().map(|(_, image)| *image)), schemas);
        let (mut inventory, observed) = observed?;
        let retry = discovered.iter().filter_map(|(&image, result)| result.as_ref().err()?.can_retry_with_credentials().then_some(image)).collect::<Vec<_>>();
        let needs_credentials = !retry.is_empty() && !operator.accounts.credentials.is_ambient() && operator.accounts.credentials.names.is_empty();
        let credentials = OptionFuture::from(needs_credentials.then(|| operator.supplier_accounts())).await.transpose();
        let (registry, unread_login) = match credentials {
            Ok(Some(accounts)) if accounts.credentials.is_ambient() || accounts.credentials.names.contains_key(AuthConfig::VARIABLE) => {
                let authorized = accounts.credentials.registry(document, operator.host)?;
                discovered.extend(authorized.resolve_all(retry).await);
                (authorized, None)
            }
            Ok(_) => (registry, None),
            Err(error) => (registry, Some(Report::new(error).to_string())),
        };
        let ((images, platforms), failed): (_, HashMap<_, _>) = discovered.into_iter().partition_map(|(reference, answer)| match answer {
            Ok((image, platforms)) => Either::Left(((reference.clone(), image), (reference.whole(), linux_architectures(&platforms)))),
            Err(error) => {
                let reason = unread_login.as_ref().filter(|_| error.can_retry_with_credentials()).cloned().unwrap_or_else(|| Report::new(error).to_string());
                Either::Right((reference, reason))
            }
        });
        let unresolved =
            users.iter().filter_map(|(owner, image)| Some((owner.root(), failed.get(image)?))).unique_by(|(owner, _)| *owner).map(|(owner, reason)| unread(owner.clone(), reason.as_str()));
        let unavailable = self.unavailable(candidates).into_iter().map(DeploymentError::from);
        inventory.failures.extend(unread_schemas.into_iter().map(|(share, error)| error.at(share)).chain(unresolved).chain(unavailable));
        inventory.platforms = platforms;
        let (repository, project) = (document.registry(self.named).map(AsRef::as_ref), operator.project.clone());
        let builds = Builds { registry, repository, document, project, sources: None, planned: BTreeMap::new(), restored: BTreeMap::new() };
        Ok((inventory, Artifacts { recovered: None, builds, images, schemas }, observed))
    }

    // --- [ARTIFACTS]

    fn releasing(&self, placement: &Placement, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> impl Iterator<Item = &'project App> {
        self.deployed(placement).filter(move |app| !waiting.contains_key(&Address::from(&app.id)))
    }

    async fn build(
        &self,
        builds: &mut Builds<'project>,
        apps: impl Iterator<Item = &'project App>,
        accepted: &Placement,
        inventory: &Inventory,
        machines: &BTreeMap<Name, Reached>,
    ) -> Vec<DeploymentError> {
        let (operator, review, is_image) = (&self.operator, self.review, |app: &App| matches!(app.source, Source::Image(_)));
        let engine = |name: &Name| machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|(docker, daemon, _)| (docker, &daemon.platform));
        let hosts = |app: &App| {
            let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.keys()).map(Id::name).unique();
            on.map(|name| (name, engine(name))).collect::<Vec<_>>()
        };
        let recorded = |app: &App| self.restored?.get(app.id.name());
        let (restored, built): (Vec<_>, Vec<_>) = apps.partition_map(|app| recorded(app).map_or(Either::Right(app), |held| Either::Left((app, held))));
        let restored = restored.into_iter().map(|(app, held)| (app.id.name(), held, if is_image(app) { Vec::new() } else { hosts(app) }));
        let unrestored = Box::pin(builds.restore(restored, |machine| platform(inventory, machine), self.bound)).await;
        let captured = |app: &Name| review.saved()?.capture_of(app);
        let is_captured = |app: &App| review.saved().is_none() || captured(app.id.name()).is_some();
        let built = built.into_iter().filter(|app| !is_image(app)).map(|app| {
            let on = hosts(app);
            let platforms = on.iter().map(|&(name, held)| held.map_or_else(|| platform(inventory, name), |(_, platform)| Some(platform.clone()))).collect::<Option<Vec<_>>>();
            (app, platforms.filter(|_| is_captured(app)).and_then(NEVec::try_from_vec), on.iter().find_map(|&(_, held)| held).or_else(|| machines.keys().find_map(engine)))
        });
        let failed = Box::pin(builds.plan(operator.host, built.collect(), (captured, matches!(review, Review::Capture)), self.bound, &operator.held.names)).await;
        unrestored.into_iter().chain(failed).map(|(app, error)| error.at(Segment::App(app))).collect()
    }

    // --- [CHANGES]

    fn contents(&self, placement: &Placement, artifacts: &Artifacts<'_>, state: &Snapshot, key: &SecretString) -> Result<BTreeMap<Name, Contents>, DeploymentError> {
        let digests = artifacts.schemas.digests().collect::<Vec<_>>();
        let waiting = crate::continuity::replacement::writers(state, &placement.dependencies)?;
        let covered = self.releasing(placement, &waiting);
        let values = crate::values::Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names };
        let contents = covered.map(|app| Ok((app.id.name().clone(), Contents::new(app, self.named, placement, &digests, &artifacts.builds, values, (state, key))?)));
        contents.collect()
    }

    async fn propose(
        self,
        mut plan: Plan,
        mut artifacts: Artifacts<'project>,
        placement: Placement,
        machines: BTreeMap<Name, Reached>,
        state: &Snapshot,
    ) -> Result<Proposal<'project>, DeploymentError> {
        let review = self.review;
        let evidence = plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: self.named.id.name().clone() })?;
        let initial = match review {
            Review::Delivery(initial) => initial,
            Review::Execute(saved) => saved.key.as_ref(),
            Review::Direct | Review::Drift | Review::Capture | Review::Recovery(_) | Review::Rotation(_) => None,
        };
        let key = state.key().or_else(|| initial.cloned()).unwrap_or_else(Snapshot::fresh_key);
        let assembled = async {
            let specifications = resources::specifications(&self, &placement, evidence, &artifacts, artifacts.recovered.as_deref().unwrap_or(state), &key).await?;
            let contents = self.contents(&placement, &artifacts, state, &key)?;
            let assignment = Assignment { planner: self, placement, machines, specifications, contents };
            let proposed = Planning::new(&assignment, evidence, state)?.proposed()?;
            Ok::<_, DeploymentError>((assignment, proposed))
        };
        let (assignment, Proposed { graph, scope, refusals, awaiting_restore }) = match assembled.await {
            Err(error) if matches!(review, Review::Drift) => {
                plan.drift.iter_mut().for_each(|report| report.unread.push(crate::drift::Unread { address: None, reason: Report::new(&error).to_string() }));
                return Ok(Proposal { plan, state: Planned::Blocked });
            }
            result => result?,
        };
        let scope = match (assignment.is_whole(), assignment.restored) {
            (true, Some(_)) if crate::continuity::lost_machine::awaiting(state)?.is_empty() => crate::rollback::scope(&graph, state),
            (false, Some(_)) => zirbana_state::Scope { write: scope.write.into_iter().chain([crate::state::environment().to_string()]).collect(), ..scope },
            _ => scope,
        }
        .reading(state.moving.values());
        let (scope, basis) = match review {
            Review::Execute(saved) => {
                let basis = saved.compare(Some((&graph, &scope)), state)?;
                saved.bind_schemas(Some(&graph), &mut artifacts.schemas)?;
                (saved.scope.clone(), basis)
            }
            Review::Capture | Review::Delivery(_) if !plan.is_partial() => {
                let basis = state.parts(&scope)?;
                let executable = Executable::capture(&assignment, &graph, (&scope, &basis), state, key.clone()).await?;
                if matches!(review, Review::Delivery(_)) {
                    executable.bind_schemas(None, &mut artifacts.schemas)?;
                }
                plan.executable = Some(Kept(Box::new(executable)));
                (scope, basis)
            }
            Review::Direct | Review::Drift | Review::Capture | Review::Delivery(_) | Review::Recovery(_) | Review::Rotation(_) => {
                let basis = state.parts(&scope)?;
                (scope, basis)
            }
        };
        plan.drift.iter_mut().for_each(|report| report.declarations(&graph, state));
        plan.awaiting_restore = awaiting_restore;
        plan.propose(graph);
        Ok(Proposal { plan, state: Planned::Ready(Box::new(Deployment { assignment, artifacts, reviewed: review.saved().map(|saved| saved.revision), scope, basis, key, refusals })) })
    }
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

async fn observe<'project>(run: &Run, mut planner: Planner<'project>) -> Result<Proposal<'project>, DeploymentError> {
    let (document, host, named, review) = (planner.operator.document, planner.operator.host, planner.named, planner.review);
    let stored = planner.operator.state().await;
    let recorded = stored.as_ref().ok();
    if let Some(state) = recorded {
        crate::continuity::lost_machine::ready(state, named)?;
        if let Some(saved) = review.saved() {
            saved.admit(document, host, state).await?;
        }
    }
    let resolve = |state: Option<&Snapshot>| {
        let candidates = placement(document, named, &state.map_or_default(Snapshot::native))?;
        if let Some(state) = state {
            crate::continuity::lost_machine::require_placement(state, named, &candidates.resources.instances)?;
        }
        Ok::<_, DeploymentError>(candidates)
    };
    let candidates = resolve(recorded)?;
    let selected = candidates.dependencies.select(&planner.selecting(), &Evidence::default())?;
    let whole = planner.is_whole();
    let includes = |routes: &[Addressed], subject: &Subject| whole || resources::includes_subject(&selected, false, (named, routes), subject);
    let surveying = |subject: &Subject| includes(&candidates.routes, subject);
    let (held, accounts, missing) = crate::accounts::requirements::deployment(&planner, &candidates, recorded, surveying).await;
    planner.operator.supplied(held, accounts);
    let (mut inventory, mut artifacts, Observed { machines, state, majors }) = planner.survey(&candidates, stored, missing, surveying).await?;
    if let Some(state) = &state {
        artifacts.recovered = Box::pin(crate::services::access::surviving(&planner.operator.project, state, &machines, &document.renames(Some(named)), run.parallel)).await?;
    }
    let mut candidates = match artifacts.recovered.as_deref() {
        Some(recovered) => {
            let resolved = resolve(Some(recovered))?;
            artifacts.schemas.relocate(&resolved.resources.instances);
            resolved
        }
        None => candidates,
    };
    if let Some(saved) = review.saved() {
        saved.bind_schemas(None, &mut artifacts.schemas)?;
    }
    let policy = run.bounded(async || crate::continuity::preflight(&document.backend, named, &planner.operator.accounts).await).await;
    inventory.failures.extend(policy.err().map(|error| error.at(&named.id)));
    inventory.failures.extend(crate::monitoring::requirements(named, &planner.operator.held).map(|error| error.at(&named.id)));
    let concerns = |subject: &Subject| includes(&candidates.routes, subject);
    let needs_workloads = candidates.processes.iter().any(|process| process.trigger.is_deferred() && concerns(&Subject::Declared((&process.process).into())))
        || candidates.resources.daemons.iter().any(|daemon| daemon.schedule.is_some() && concerns(&Subject::Declared((&daemon.id).into())))
        || candidates.resources.containers.iter().any(|container| container.run == zirbana::container::Run::Manual && concerns(&Subject::Declared((&container.id).into())));
    let needs_alerts = crate::monitoring::enabled(named)
        && (named.backup.as_ref().is_some_and(|backup| backup.schedule.is_some())
            || named.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some())
            || candidates.resources.instances.iter().flat_map(|instance| &instance.shares).any(|share| share.kind.messages().next().is_some()));
    if (needs_workloads || needs_alerts) && state.is_some() {
        let installed = document.state.is_some() && crate::controller::installed(&planner.operator.store().await?.environment(named.id.name())).await?;
        if !installed {
            inventory
                .notes
                .extend(needs_workloads.then(|| "Scheduled and on-demand workloads need an installed controller to run in the background. The controller uses a shared state store.".to_owned()));
            inventory.notes.extend(needs_alerts.then(|| "Backup age, restore rehearsals and dead-job alerts need a controller with shared state.".to_owned()));
        }
    }
    iter::zip(&mut candidates.resources.instances, majors).for_each(|(instance, major)| instance.placed.major = major);
    let evidence = artifacts.recovered.as_deref().or(state.as_ref());
    let assigned = inventory.assign(&planner, &candidates, evidence, &machines, run.deadline()).await;
    if let Some(accepted) = &assigned {
        inventory.unscheduled = inventory.unscheduled.or_else(|| crate::continuity::schedule::isolation(named, accepted).err());
        let gateway = evidence.map(|known| crate::ingress::owner(accepted, known)).transpose()?.flatten();
        let gateway = gateway.as_ref().or(accepted.ingress.as_ref());
        inventory.failures.extend(crate::monitoring::heartbeat_prerequisite(named, gateway, &accepted.routes).map(|error| error.at(&named.id)));
    }
    if let Some((accepted, known)) = assigned.as_ref().zip(evidence) {
        let reviewing = (!matches!(review, Review::Recovery(_))).then(|| inventory.rollout(&planner, accepted, &machines, &artifacts.schemas, known));
        let (_, supervised) = tokio::join!(OptionFuture::from(reviewing), supervised(&planner, accepted, &machines, known));
        inventory.supervise(supervised);
        let managing = |subject: &Subject| whole || resources::includes_subject(&accepted.selection, true, (named, &accepted.routes), subject);
        inventory.manage(&planner, accepted, managing, known).await;
    }
    if let Some(known) = evidence {
        inventory.coverage = Some(crate::continuity::Coverage::of(&candidates.resources.instances, named, Some(known)));
        inventory.renamed.clone_from(&known.moving);
        let undeclared = crate::retirement::resources::undeclared(known, named, |address| crate::ingress::declares(&candidates, address));
        let leaving = planner.operator.topology(named).obsolete(known);
        let undeclared = undeclared.into_iter().filter(|address| !leaving.contains(address));
        let awaited = inventory.awaited.iter().map(|name| (known.services.address(name), Stays::Awaited));
        let former = known.former(named).map(|machine| ((&machine.id).into(), Stays::Former));
        let departed = known.departed(named).map(|machine| (machine, Stays::Read)).chain(former);
        inventory.undeclared = undeclared.map(|address| (address.clone(), Stays::of(known, &address))).chain(departed).chain(awaited).collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.basis()));
    let excluded = inventory.excluded_operators().next().is_some();
    if let Some(accepted) = assigned.as_ref().filter(|_| !excluded && !inventory.is_blocked() && !matches!(review, Review::Drift)) {
        planner.include_dependencies(accepted)?;
        let waiting = state.as_ref().map(|state| crate::continuity::replacement::writers(state, &accepted.dependencies)).transpose()?.unwrap_or_default();
        let built = planner.releasing(accepted, &waiting);
        let failed = planner.build(&mut artifacts.builds, built, accepted, &inventory, &machines).await;
        inventory.failures.extend(failed);
    }
    let mut drift = crate::drift::Report::new(document.backend.clone(), named.id.name().clone());
    Box::pin(drift.read(&planner, &candidates, (assigned.as_ref(), &selected), &inventory, &machines, state.as_ref())).await;
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named(document, named, accepted, artifacts.images.values(), inventory),
        None => Plan::unplaced(document, named, &candidates, artifacts.images.values(), inventory),
    };
    plan.drift = Some(drift);
    plan.record_inputs(basis, &artifacts.builds, &artifacts.schemas);
    let Some(state) = state.filter(|_| basis.is_some()) else { return Ok(Proposal { plan, state: Planned::Blocked }) };
    match assigned {
        _ if excluded && !plan.backup_unavailable() => Ok(Proposal { plan, state: Planned::Opening(Box::new(Opening { planner, ingress: named.public_ingress(&candidates.routes), state })) }),
        Some(placement) if !excluded && plan.inventory().is_some_and(|reviewed| !reviewed.is_blocked()) => planner.propose(plan, artifacts, placement, machines, &state).await,
        _ => Ok(Proposal { plan, state: Planned::Blocked }),
    }
}

pub async fn inspect(run: &Run, document: &Document, environment: &Target, apps: &Apps, host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local if !apps.is_empty() => Err(unselectable()),
        Target::Local => run.bounded(async || Box::pin(LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await?.inspect()).await).await,
        Target::Named(name) => Ok(Proposal::planned(run, document, name, apps, host, if saves { Review::Capture } else { Review::Direct }).await?.plan),
    }
}

pub(crate) async fn drift(run: &Run, document: &Document, name: &Name, host: &Host) -> Result<crate::drift::Report, DeploymentError> {
    let proposal = Proposal::planned(run, document, name, &Apps::new(), host, Review::Drift).await?;
    proposal.plan.drift.ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use executable::Executable;
