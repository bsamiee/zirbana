use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os, Platform};
use secrecy::SecretString;
use serde_json::Value;
use uuid::Uuid;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::program::{Destination, Input};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Ingress};
use zirbana::values::View;
use zirbana::{app::App, app::source::Source, environment::Environment};
use zirbana::{machine::Reach, names::Name};
use zirbana_backup::Archive;
use zirbana_placement::connection::Access;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_provisioning::graph::{Graph, Wait};
use zirbana_registry::{PinnedImage, platforms};
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::accounts::requirements::Missing;
use crate::application::image::{BuildValues, Builds};
use crate::changes::{DesiredChange, writes};
use crate::continuity::sanitized;
use crate::definition::disclosure::Kept;
use crate::definition::target::{Apps, Target, environment, placement, unavailable, unselectable};
use crate::definition::values::{Suppliers, Unstarted, Values};
use crate::grants::{Grants, reach};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::daemons::trust;
use crate::operator::Operator;
use crate::plan::graph::{Assignment, Planning, Proposed};
use crate::plan::inventory::supervision::supervised;
use crate::plan::inventory::{Inventory, Observed, Reached, Stays, unread};
use crate::plan::report::Plan;
use crate::plan::values::{MachineAddresses, Unread};
use crate::services::external::ExternalRequest;
use crate::services::hosted;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::copies::{CopiedResource, CopySource, DataCopy};
use crate::state::release::{Contents, Release};
use crate::state::{Basis, Snapshot, claimed, environment_address, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod drift;
mod executable;
pub(crate) mod graph;
pub mod inventory;
pub mod report;
pub(crate) mod resources;
pub mod values;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Review<'plan> {
    Direct,
    Drift,
    Capture,
    Preview(Original<'plan>),
    Delivery { key: Option<&'plan SecretString>, original: Option<Original<'plan>> },
    Execute(&'plan Executable),
    Recovery(&'plan BTreeSet<Address>),
    Repair(Revision),
    Rotation(&'plan BTreeSet<Address>, Option<&'plan Snapshot>),
}

impl<'plan> Review<'plan> {
    pub(crate) const fn saved(self) -> Option<&'plan Executable> { if let Self::Execute(saved) = self { Some(saved) } else { None } }

    const fn revision(self) -> Option<Revision> {
        match self {
            Self::Execute(saved) => Some(saved.revision),
            Self::Repair(revision) => Some(revision),
            Self::Direct | Self::Drift | Self::Capture | Self::Preview(_) | Self::Delivery { .. } | Self::Recovery(_) | Self::Rotation(..) => None,
        }
    }

    pub(crate) const fn original(self) -> Option<Original<'plan>> {
        match self {
            Self::Preview(original) => Some(original),
            Self::Delivery { original, .. } => original,
            _ => None,
        }
    }

    pub(crate) const fn recovery(self) -> Option<&'plan BTreeSet<Address>> {
        match self {
            Self::Recovery(owners) | Self::Rotation(owners, _) => Some(owners),
            _ => None,
        }
    }

    const fn expected(self) -> Option<&'plan Snapshot> { if let Self::Rotation(_, expected) = self { expected } else { None } }

    pub(crate) async fn proposal(
        self,
        run: &Run,
        document: &'plan Document,
        name: &Name,
        (apps, restored): (Apps, Option<&'plan BTreeMap<Name, Release>>),
        host: &'plan Host,
    ) -> Result<Proposal<'plan>, DeploymentError> {
        let named = environment(document, name)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let planner = Planner { operator, named, apps, restored, bound: run.parallel, review: self, grants: Grants::default() };
        run.observing(async || Box::pin(observe(run, planner)).await).await
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Original<'plan> {
    pub document: &'plan Document,
    pub environment: &'plan Name,
    pub schedules: bool,
}

impl Original<'_> {
    async fn archives(self, run: &Run, host: &Host, resources: &BTreeSet<Address>, state: &Snapshot) -> Result<BTreeMap<Address, CopiedResource>, DeploymentError> {
        let is_filled = match &state.copy {
            Some(DataCopy::Awaited { .. }) => false,
            Some(DataCopy::Published(_)) => true,
            None => state.services.instances.values().any(record::Instance::keeps_data),
        };
        if is_filled || resources.is_empty() {
            return Ok(BTreeMap::new());
        }
        let found = sanitized::find(run, self.document, self.environment, host, resources).await?;
        Ok(found.into_iter().map(|(owner, Archive { id, captured, .. })| (owner, self.copied(id, captured))).collect())
    }

    pub(crate) fn copied(self, archive: Uuid, captured: Timestamp) -> CopiedResource {
        CopiedResource { source: CopySource::Environment { name: self.environment.clone(), archive }, captured, cleared: None }
    }
}

#[derive(derive_more::Debug)]
#[debug("Proposal {{ plan: {plan:?} }}")]
pub struct Proposal<'project> {
    pub(crate) plan: Plan,
    pub(crate) state: Planned<'project>,
}

pub(crate) enum Planned<'project> {
    Blocked,
    Opening(Box<Opening<'project>>),
    Ready(Box<Deployment<'project>>),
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
        restored: &'project BTreeMap<Name, Release>,
        apps: &Apps,
        review: Review<'project>,
    ) -> Result<Self, DeploymentError> {
        review.proposal(run, document, name, (apps.clone(), Some(restored)), host).await
    }

    pub(crate) fn into_report(self) -> Plan { self.plan }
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
    pub basis: Basis,
    pub key: SecretString,
    pub refusals: BTreeMap<Address, String>,
}

impl Deployment<'_> {
    pub(crate) fn leaves_out(&self, address: &Address) -> bool { self.refusals.contains_key(address) || self.refusals.contains_key(&graph::unit(address)) }
}

pub(crate) struct Planner<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub restored: Option<&'project BTreeMap<Name, Release>>,
    pub bound: NonZero<usize>,
    pub review: Review<'project>,
    pub grants: Grants,
}

impl<'project> Planner<'project> {
    fn values(&self) -> Values<'_> { Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names } }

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
        let values = self.values();
        let builds = values.view().apps().filter(|app| self.restored.is_none_or(|restored| !restored.contains_key(app.id.name()))).flat_map(|app| values.build(app));
        let programs = values.programs().chain(builds).flat_map(|program| program.unavailable()).unique();
        let [system, user] = [EngineHome::System, EngineHome::User(Path::new("~"))].map(|home| trust(home, &self.operator.project));
        let hosts = BTreeMap::new();
        let trusted = instances.iter().filter(|instance| instance.placed.provider().is_some()).flat_map(|instance| {
            let access = [Access::Bridge { proxy: None }, Access::Host { hosts: &hosts, trust: &system }, Access::Host { hosts: &hosts, trust: &user }];
            access.map(|access| (access.authority(instance.name()), instance.address()))
        });
        let trusted = trusted.collect::<BTreeMap<_, _>>();
        let displacing = values.view().running().flat_map(|program| program.inputs).filter_map(|Input { at, destination, .. }| {
            let Destination::File(path, _) = destination else { return None };
            let server = trusted.get(path)?;
            Some(at.refuse(format!("programs that connect to `{server}` find its certificate authority at this path. Choose another one")))
        });
        let is_grantable = |object: &Address| {
            let mut serving = instances.iter().filter(|instance| instance.placed.provider().is_none()).flat_map(|instance| &instance.shares);
            object.kind() == Kind::Database && serving.any(|share| share.owner == *object)
        };
        let granted = Site::from(&self.named.id).rows("grants", &self.named.grants).filter(|(_, grant)| !is_grantable(&grant.from));
        let ungranted = granted.map(|(at, grant)| {
            let reason = "cannot be granted to another backend yet. A grant covers a PostgreSQL database whose server runs on a machine of this environment";
            Refusal { related: [at.key("from")].into(), ..Site::from(grant.from.clone()).refuse(reason) }
        });
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(programs).chain(ungranted).chain(displacing).collect()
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
        let read = async |folder: &Path| match self.review.saved().and_then(|saved| saved.files(folder)) {
            Some(files) => Ok(files),
            None => operator.host.read_sql(folder).await,
        };
        let schemas = async {
            match applied {
                Some(applied) => (applied, Vec::new()),
                None => SchemaInputs::capture(read, instances, self.bound, includes).await,
            }
        };
        let discovering = join_all(users.iter().map(|(_, image)| *image).unique().map(async |image| (image, registry.resolve(image).await)));
        let (observed, discovered, (schemas, unread_schemas)) = tokio::join!(Box::pin(Inventory::observe(self, candidates, missing, stored, &concerns)), discovering, schemas);
        let (mut inventory, observed) = observed?;
        let architectures = |platforms: Vec<Platform>| {
            let linux = platforms.into_iter().filter(|platform| platform.os() == &Os::Linux).map(|platform| platform.architecture().clone());
            linux.sorted_by_cached_key(Arch::to_string).dedup().collect::<Vec<_>>()
        };
        let ((images, platforms), failed): (_, HashMap<_, _>) = discovered.into_iter().partition_map(|(reference, answer)| match answer {
            Ok((image, platforms)) => Either::Left(((reference.clone(), image), (reference.whole(), architectures(platforms)))),
            Err(error) => Either::Right((reference, Report::new(error).to_string())),
        });
        let unresolved =
            users.iter().filter_map(|(owner, image)| Some((owner.root(), failed.get(image)?))).unique_by(|(owner, _)| *owner).map(|(owner, reason)| unread(owner.clone(), reason.as_str()));
        let unavailable = self.unavailable(candidates).into_iter().map(DeploymentError::from);
        inventory.failures.extend(unread_schemas.into_iter().map(|(share, error)| error.at(share)).chain(unresolved).chain(unavailable));
        inventory.platforms = platforms;
        let (repository, project) = (document.registry(self.named).map(AsRef::as_ref), operator.project.clone());
        let builds = Builds { registry, repository, document, project, sources: None, values: BTreeMap::new(), planned: BTreeMap::new(), restored: BTreeMap::new() };
        Ok((inventory, Artifacts { recovered: None, builds, images, schemas }, observed))
    }

    fn compare(&self, inventory: &mut Inventory, machines: &BTreeMap<Name, Reached>, includes: impl Fn(&Address) -> bool) -> Vec<DesiredChange> {
        let values = self.values();
        let requests = match (self.restored, self.review) {
            (Some(_), _) | (None, Review::Recovery(_)) => Vec::new(),
            (None, _) => ExternalRequest::declared(values.view()).filter(|bound| includes(&bound.address.root().clone().into())).collect(),
        };
        let addresses = MachineAddresses { environment: self.named, inventory, machines };
        let compared = requests.iter().map(|bound| bound.observe(values, &addresses)).collect_vec();
        let changes = requests.iter().zip(compared).map(|(bound, shown)| {
            let shown = shown.unwrap_or_else(|error| {
                inventory.failures.push(error.at(bound.address.clone()));
                None
            });
            bound.change(values.view(), shown.as_ref())
        });
        changes.collect()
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
        let addresses = MachineAddresses { environment: self.named, inventory, machines };
        let (built, unresolved): (Vec<_>, Vec<_>) = built.into_iter().filter(|app| !is_image(app)).partition_map(|app| {
            let on = hosts(app);
            let platforms = on.iter().map(|&(name, held)| held.map_or_else(|| platform(inventory, name), |(_, platform)| Some(platform.clone()))).collect::<Option<Vec<_>>>();
            let (platforms, engine) = (platforms.filter(|_| is_captured(app)).and_then(NEVec::try_from_vec), on.iter().find_map(|&(_, held)| held).or_else(|| machines.keys().find_map(engine)));
            match BuildValues::resolve(self.values(), app, &addresses) {
                Ok(values) => Either::Left((app, values, platforms, engine)),
                Err(error) => Either::Right((app.id.name().clone(), error)),
            }
        });
        let failed = Box::pin(builds.plan(operator.host, built, (captured, matches!(review, Review::Capture)), self.bound)).await;
        unrestored.into_iter().chain(unresolved).chain(failed).map(|(app, error)| error.at(Segment::App(app))).collect()
    }

    // --- [CHANGES]

    fn contents(&self, placement: &Placement, artifacts: &Artifacts<'_>, state: &Snapshot, key: &SecretString) -> Result<BTreeMap<Name, Contents>, DeploymentError> {
        let digests = artifacts.schemas.digests().collect::<Vec<_>>();
        let waiting = crate::continuity::replacement::writers(state, &placement.dependencies)?;
        let contents = self.releasing(placement, &waiting).map(|app| {
            let supplied = (self.values(), self.grants.generations(&(&app.id).into()));
            Ok((app.id.name().clone(), Contents::new(app, self.named, placement, &digests, &artifacts.builds, supplied, (state, key))?))
        });
        contents.collect()
    }

    async fn propose(
        self,
        mut plan: Plan,
        (mut artifacts, external): (Artifacts<'project>, Vec<DesiredChange>),
        placement: Placement,
        machines: BTreeMap<Name, Reached>,
        state: &Snapshot,
    ) -> Result<Proposal<'project>, DeploymentError> {
        let review = self.review;
        let evidence = plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: self.named.id.name().clone() })?;
        let initial = match review {
            Review::Delivery { key, .. } => key,
            Review::Execute(saved) => saved.key.as_ref(),
            Review::Direct | Review::Drift | Review::Capture | Review::Preview(_) | Review::Recovery(_) | Review::Repair(_) | Review::Rotation(..) => None,
        };
        let key = state.key().or_else(|| initial.cloned()).unwrap_or_else(Snapshot::fresh_key);
        let assembled = async {
            let specifications = resources::specifications(&self, &placement, evidence, &artifacts, artifacts.recovered.as_deref().unwrap_or(state), &key).await?;
            let contents = self.contents(&placement, &artifacts, state, &key)?;
            let assignment = Assignment { planner: self, placement, machines, specifications, contents, external };
            let proposed = Planning::new(&assignment, evidence, state)?.proposed()?;
            Ok::<_, DeploymentError>((assignment, proposed))
        };
        let (assignment, Proposed { graph, scope, refusals, awaiting_restore }) = match assembled.await {
            Err(error) if matches!(review, Review::Drift) => {
                plan.drift.iter_mut().for_each(|report| report.unread.push(drift::Unread { address: None, reason: Report::new(&error).to_string() }));
                return Ok(Proposal { plan, state: Planned::Blocked });
            }
            result => result?,
        };
        let scope = match (assignment.is_whole(), assignment.restored) {
            (true, Some(_)) if crate::continuity::lost_machine::awaiting(state)?.is_empty() => restoring(&graph, state),
            (false, Some(_)) => zirbana_state::Scope { write: scope.write.into_iter().chain([environment_address().to_string()]).collect(), ..scope },
            _ => scope,
        }
        .reading(state.moving.values());
        let basis = match review {
            Review::Execute(saved) => {
                let basis = saved.compare(Some((&graph, &scope)), state)?;
                saved.bind_schemas(Some(&graph), &mut artifacts.schemas)?;
                basis
            }
            Review::Capture | Review::Delivery { .. } if !plan.is_partial() => {
                let basis = Basis::of(state, scope)?;
                let executable = Executable::capture(&assignment, &graph, &artifacts.schemas, basis.clone(), state, key.clone()).await?;
                if matches!(review, Review::Delivery { .. }) {
                    executable.bind_schemas(None, &mut artifacts.schemas)?;
                }
                plan.executable = Some(Kept(Box::new(executable)));
                basis
            }
            Review::Direct | Review::Drift | Review::Capture | Review::Preview(_) | Review::Delivery { .. } | Review::Recovery(_) | Review::Repair(_) | Review::Rotation(..) =>
                Basis::of(state, scope)?,
        };
        plan.drift.iter_mut().for_each(|report| report.declarations(&graph, state));
        plan.awaiting_restore = awaiting_restore.into_iter().map(|(address, owners)| (address, owners.into_iter().map(|owner| (owner.into(), Wait::Restore)).collect())).collect();
        plan.propose(graph);
        Ok(Proposal { plan, state: Planned::Ready(Box::new(Deployment { assignment, artifacts, reviewed: review.revision(), basis, key, refusals })) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn restoring(graph: &Graph<Address, Value>, state: &Snapshot) -> zirbana_state::Scope {
    let changed = writes(graph).flat_map(|change| change.part_of.iter().chain([&change.address])).map(|address| match address.segments() {
        [machine @ Segment::Machine(_), Segment::Runtime] => machine.clone().into(),
        _ => claimed(address),
    });
    zirbana_state::Scope::write(changed.chain(state.holders().cloned()).chain([environment_address()])).reading(graph.iter().map(|change| change.address.clone()).chain([Segment::Backup.into()]))
}

pub(crate) fn platform(inventory: &Inventory, machine: &Name) -> Option<Platform> {
    let architecture = inventory.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
    Some(platforms::new(Os::Linux, architecture.clone(), None))
}

async fn observe<'project>(run: &Run, mut planner: Planner<'project>) -> Result<Proposal<'project>, DeploymentError> {
    let (document, host, named, review) = (planner.operator.document, planner.operator.host, planner.named, planner.review);
    let stored = match review.expected() {
        Some(expected) => Ok(expected.clone()),
        None => planner.operator.state().await,
    };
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
    planner.grants = Grants::read(&planner.operator, recorded).await;
    let (mut inventory, mut artifacts, Observed { machines, state, majors }) = planner.survey(&candidates, stored, missing, surveying).await?;
    inventory.notes.extend(planner.grants.failure().filter(|_| state.is_some()).map(|reason| format!("What this environment grants and imports could not be read: {reason}")));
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
    if let Some((original, state)) = review.original().zip(state.as_ref()) {
        let owners = candidates.resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| !share.is_read()).map(|share| &share.owner);
        let resources = owners.filter(|owner| matches!(owner.kind(), Kind::Database | Kind::Kv | Kind::Bucket)).cloned().collect::<BTreeSet<_>>();
        let found = Box::pin(original.archives(run, host, &resources, state)).await;
        inventory.copies = inventory.settle(Segment::Backup, found).unwrap_or_default();
        let empty = resources.iter().filter(|owner| !inventory.copies.is_empty() && !inventory.copies.contains_key(*owner));
        inventory.notes.extend(empty.map(|owner| format!("{owner} starts without data, as `{}` has no sanitized archive of it", original.environment)));
    }
    let policy = run.bounded(async || crate::continuity::preflight(&document.backend, named, &planner.operator.accounts).await).await;
    inventory.failures.extend(policy.err().map(|error| error.at(&named.id)));
    inventory.failures.extend(crate::observation::monitoring::requirements(named, &planner.operator.held).map(|error| error.at(&named.id)));
    let concerns = |subject: &Subject| includes(&candidates.routes, subject);
    let needs_workloads = candidates.processes.iter().any(|process| process.trigger.is_deferred() && concerns(&Subject::Declared((&process.process).into())))
        || candidates.resources.daemons.iter().any(|daemon| daemon.schedule.is_some() && concerns(&Subject::Declared((&daemon.id).into())))
        || candidates.resources.containers.iter().any(|container| container.run == zirbana::container::Run::Manual && concerns(&Subject::Declared((&container.id).into())));
    let needs_alerts = crate::observation::monitoring::enabled(named)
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
        inventory.unscheduled =
            inventory.unscheduled.or_else(|| crate::continuity::schedule::isolation(named, accepted).err().or_else(|| sanitized::unscheduled(document, named, &accepted.resources.instances)));
        let gateway = evidence.map(|known| crate::network::ingress::owner(accepted, known)).transpose()?.flatten();
        let gateway = gateway.as_ref().or(accepted.ingress.as_ref());
        inventory.failures.extend(crate::observation::monitoring::heartbeat_prerequisite(named, gateway, &accepted.routes).map(|error| error.at(&named.id)));
    }
    if let Some((accepted, known)) = assigned.as_ref().zip(evidence) {
        let connected = machines.iter().filter_map(|(name, reached)| Some((name, inventory.machines.get(name)?.host.as_ref()?, &reached.connection)));
        let hosts = reach::hosts((document, named), (&inventory, known), connected)?;
        inventory.consumers = reach::paths(accepted, known, &hosts, &planner.grants);
        planner.grants = planner.grants.located(named, hosts);
        inventory.notes.extend(inventory.consumers.iter().map(|(service, paths)| format!("{} answers other backends: {paths}", known.services.address(service))));
        let reviewing = (!matches!(review, Review::Recovery(_))).then(|| inventory.rollout(&planner, accepted, &machines, &artifacts.schemas, known));
        let (_, supervised) = tokio::join!(OptionFuture::from(reviewing), supervised(&planner, accepted, &machines, known));
        inventory.supervise(supervised);
        let managing = |subject: &Subject| whole || resources::includes_subject(&accepted.selection, true, (named, &accepted.routes), subject);
        inventory.manage(&planner, accepted, managing, known).await;
    }
    if let Some(known) = evidence {
        inventory.coverage = Some(crate::continuity::Coverage::of(&candidates.resources.instances, named, Some(known)));
        inventory.renamed.clone_from(&known.moving);
        let undeclared = crate::retirement::selection::undeclared(known, named, |address| crate::network::ingress::declares(&candidates, address));
        let leaving = planner.operator.topology(named).obsolete(known);
        let undeclared = undeclared.into_iter().filter(|address| !leaving.contains(address));
        let awaited = inventory.awaited.iter().map(|name| (known.services.address(name), Stays::Awaited));
        let former = known.former(named).map(|machine| ((&machine.id).into(), Stays::Former));
        let departed = known.departed(named).map(|machine| (machine, Stays::Read)).chain(former);
        inventory.undeclared = undeclared.map(|address| (address.clone(), Stays::of(known, &address))).chain(departed).chain(awaited).collect();
    }
    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.fingerprint()));
    let excluded = inventory.excluded_operators().next().is_some();
    if let Some(accepted) = assigned.as_ref().filter(|_| !excluded && !inventory.is_blocked() && !matches!(review, Review::Drift)) {
        planner.include_dependencies(accepted)?;
        let waiting = state.as_ref().map(|state| crate::continuity::replacement::writers(state, &accepted.dependencies)).transpose()?.unwrap_or_default();
        let built = planner.releasing(accepted, &waiting);
        let failed = planner.build(&mut artifacts.builds, built, accepted, &inventory, &machines).await;
        inventory.failures.extend(failed);
    }
    let external = planner.compare(&mut inventory, &machines, |app| concerns(&Subject::Declared(app.clone())));
    let view = View { document, environment: Some(named) };
    inventory.notes.extend(ExternalRequest::declared(view).flat_map(|bound| bound.refused_tasks().map(|(_, refusal)| refusal.reason.to_string()).collect_vec()));
    let unapplied = grouped::<_, _, Vec<_>>(view.unapplied().map(|(database, field)| (database, [format!("`{field}`")])));
    inventory.notes.extend(unapplied.into_iter().map(|(database, fields)| format!("{database} keeps the schema it has, so {} of its request apply elsewhere alone", fields.join(", "))));
    let mut drift = drift::Report::new(document.backend.clone(), named.id.name().clone());
    Box::pin(drift.read(&planner, &candidates, (assigned.as_ref(), &selected), &inventory, &machines, state.as_ref())).await;
    let addresses = MachineAddresses { environment: named, inventory: &inventory, machines: &machines };
    let inputs = match (assigned.as_ref(), evidence) {
        (Some(accepted), Some(known)) => values::placed(planner.values(), (&planner.operator.project, &known.services, &planner.grants), accepted, addresses),
        (None, Some(_)) => values::inputs(planner.values(), |_| nev![Box::new(Unstarted) as Box<dyn Suppliers>]),
        (_, None) => values::inputs(planner.values(), |_| nev![Box::new(Unread) as Box<dyn Suppliers>]),
    };
    let mut plan = match assigned.as_ref() {
        Some(accepted) => Plan::named((document, named), accepted, artifacts.images.values(), inventory, inputs),
        None => Plan::unplaced((document, named), &candidates, artifacts.images.values(), inventory, inputs),
    };
    plan.drift = Some(drift);
    plan.imports = assigned.as_ref().map_or_default(|accepted| planner.grants.contracts(&planner.grants.missing(Some(accepted))));
    plan.record_inputs(basis, &artifacts.builds, &artifacts.schemas);
    let Some(state) = state.filter(|_| basis.is_some()) else { return Ok(Proposal { plan, state: Planned::Blocked }) };
    match assigned {
        _ if excluded && !plan.backup_unavailable() => Ok(Proposal { plan, state: Planned::Opening(Box::new(Opening { planner, ingress: named.public_ingress(&candidates.routes), state })) }),
        Some(placement) if !excluded && plan.inventory().is_some_and(|reviewed| !reviewed.is_blocked()) => Box::pin(planner.propose(plan, (artifacts, external), placement, machines, &state)).await,
        _ => Ok(Proposal { plan, state: Planned::Blocked }),
    }
}

pub async fn inspect(run: &Run, document: &Document, environment: &Target, apps: &Apps, host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    match environment {
        Target::Local if !apps.is_empty() => Err(unselectable()),
        Target::Local => crate::development::inspect(run, document, host).await,
        Target::Named(name) => Ok(Proposal::planned(run, document, name, apps, host, if saves { Review::Capture } else { Review::Direct }).await?.plan),
    }
}

pub(crate) async fn drift(run: &Run, document: &Document, name: &Name, host: &Host) -> Result<drift::Report, DeploymentError> {
    let proposal = Proposal::planned(run, document, name, &Apps::new(), host, Review::Drift).await?;
    proposal.plan.drift.ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use executable::Executable;
pub(crate) use executable::{seal, unseal};
