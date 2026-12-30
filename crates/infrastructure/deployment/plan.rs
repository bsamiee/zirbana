use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;
use std::sync::OnceLock;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Os, Platform};
use secrecy::SecretString;
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{Failover, Place, Replicas, Standbys};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::overrides::Override;
use zirbana::program::{Destination, Input};
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Ingress};
use zirbana::values::{Supplier, View};
use zirbana::{app::App, app::source::Source, environment::Environment};
use zirbana_backup::Archive;
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, authority, shared_authority};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources::Resources;
use zirbana_placement::scheduling;
use zirbana_placement::selection::{Change, Member, Reason, Role, Selection};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_postgres::docker::EndpointPlan;
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_provisioning::graph::{Graph, Wait};
use zirbana_provisioning::record::Record;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_state::Scope;
use zirbana_state::exchange::{Grant, Permit};
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::accounts::requirements::{self, Missing};
use crate::application::artifacts::{Artifact, Deferral, Origin, ServingImage};
use crate::application::builders::{Builders, MachineEngine};
use crate::application::image::Builds;
use crate::application::observation::Workloads;
use crate::application::sources::BuildValues;
use crate::changes::{DesiredAction, DesiredChange, machine_address, writes};
use crate::continuity::{archive_prefix, lost_machine, replacement, sanitized};
use crate::definition::disclosure::Kept;
use crate::definition::target::{Apps, environment, placement, unavailable};
use crate::definition::values::{Program, Suppliers, Unstarted, Values, authority_path};
use crate::errors::refused;
use crate::grants::{Grants, consumers, imports::MissingImport, pool_users, yielding_borrowers};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, boxed};
use crate::machines::daemons::trust;
use crate::machines::filesystems;
use crate::machines::hosts::Reached;
use crate::network::certificates;
use crate::network::connectivity::Connectivity;
use crate::observation::monitoring;
use crate::operator::Operator;
use crate::plan::graph::{Assignment, Planning, Proposed, Refusals};
use crate::plan::inventory::rollout::servers;
use crate::plan::inventory::supervision::supervised;
use crate::plan::inventory::{Inventory, Observed, providers, unread};
use crate::plan::notes::{Note, Unattended};
use crate::plan::report::Plan;
use crate::plan::values::{MachineAddresses, Unread};
use crate::releases::machines::resizes;
use crate::releases::promotion::{Unpromotable, changed_schemas};
use crate::services::external::ExternalRequest;
use crate::services::hosted;
use crate::services::postgres::queues::exchange::{MessageExchange, messaging};
use crate::services::postgres::queues::relays::RelayHost;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::controllers::Fleet;
use crate::state::copies::{CopiedResource, CopySource, DataCopy};
use crate::state::grants::Backends;
use crate::state::plans::PlannedImage;
use crate::state::release::{Contents, Release, WaitingVersion};
use crate::state::volumes::VolumeEntry;
use crate::state::work::branches::ServerBranch;
use crate::state::work::{Infrastructure, Resource, Work};
use crate::state::{Basis, Snapshot, claimed, environment_address, record};

// --- [MODULES] -------------------------------------------------------------------------

mod clusters;
pub mod drift;
mod executable;
pub(crate) mod graph;
mod intended;
pub mod inventory;
pub mod notes;
pub mod report;
pub(crate) mod resources;
pub mod rollouts;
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
    Machine(Cut<'plan>),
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
            Self::Direct | Self::Drift | Self::Capture | Self::Preview(_) | Self::Delivery { .. } | Self::Machine(..) | Self::Recovery(_) | Self::Rotation(..) => None,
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

    pub(crate) const fn machine(self) -> Option<Cut<'plan>> { if let Self::Machine(cut) = self { Some(cut) } else { None } }

    pub(crate) const fn restates(self) -> bool { !matches!(self, Self::Machine(..) | Self::Recovery(_) | Self::Rotation(..)) }

    pub(crate) fn opens_release(self, state: &Snapshot) -> bool { !matches!(self, Self::Repair(_)) || state.releases.pending().is_some() }

    const fn keeps_versions(self) -> bool { matches!(self, Self::Machine(..) | Self::Recovery(_) | Self::Repair(_)) }

    const fn reports_drift(self) -> bool { !matches!(self, Self::Machine(..) | Self::Repair(_)) }

    const fn shows_prices(self) -> bool { !matches!(self, Self::Drift | Self::Machine(..) | Self::Repair(_)) }

    const fn expected(self) -> Option<&'plan Snapshot> { if let Self::Rotation(_, expected) = self { expected } else { None } }

    pub(crate) async fn proposal(
        self,
        run: &Run,
        document: &'plan Document,
        name: &Name,
        (apps, restored, intended): (Apps, Option<&'plan BTreeMap<Name, Release>>, Option<&'plan Intended<'plan>>),
        host: &'plan Host,
    ) -> Result<Proposal<'plan>, DeploymentError> {
        let named = environment(document, name)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let planner = Planner { operator, named, apps, restored, intended, bound: run.parallel, review: self, grants: Grants::default(), left_alone: BTreeSet::new() };
        let planning = run.observing(async || {
            tokio::select! {
                biased;
                proposal = boxed(|| observe(run, planner)) => proposal,
                Err(unread) = host.engine.release_identity() => Err(unread.into()),
            }
        });
        planning.await
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Cut<'plan> {
    pub machine: &'plan Id<{ Kind::Machine }>,
    pub workloads: &'plan BTreeSet<Address>,
    pub scope: &'plan Scope,
}

#[derive(Clone, Copy)]
pub(crate) struct Original<'plan> {
    pub document: &'plan Document,
    pub environment: &'plan Name,
    pub schedules: bool,
    pub expires: Timestamp,
}

impl Original<'_> {
    fn is_filled(state: &Snapshot) -> bool {
        match &state.copy {
            Some(DataCopy::Awaited { .. }) => false,
            Some(DataCopy::Published(_)) => true,
            None => state.services.instances.values().any(record::Instance::keeps_data),
        }
    }

    async fn archives(self, run: &Run, host: &Host, resources: &BTreeSet<Address>, state: &Snapshot) -> Result<BTreeMap<Address, CopiedResource>, DeploymentError> {
        if Self::is_filled(state) || resources.is_empty() {
            return Ok(BTreeMap::new());
        }
        let found = sanitized::find(run, self.document, self.environment, host, resources).await?;
        Ok(found.into_iter().map(|(owner, Archive { id, captured, .. })| (owner, self.copied(id, captured))).collect())
    }

    pub(crate) fn copied(self, archive: Uuid, captured: Timestamp) -> CopiedResource {
        CopiedResource { source: CopySource::Environment { name: self.environment.clone().into(), archive }, captured, cleared: None }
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
    pub async fn prepare(run: &Run, intended: &'project Intended<'_>, apps: &Apps, host: &'project Host) -> Result<Self, DeploymentError> {
        Self::planned(run, intended, apps, host, Review::Direct).await
    }

    pub(crate) async fn planned(run: &Run, intended: &'project Intended<'_>, apps: &Apps, host: &'project Host, review: Review<'project>) -> Result<Self, DeploymentError> {
        boxed(|| review.proposal(run, &intended.document, &intended.environment, (apps.clone(), None, Some(intended)), host)).await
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
        boxed(|| review.proposal(run, document, name, (apps.clone(), Some(restored), None), host)).await
    }

    pub(crate) fn into_report(self) -> Plan { self.plan }
}

pub(crate) struct Artifacts<'project> {
    pub recovered: Option<Box<Snapshot>>,
    pub builds: Builds<'project>,
    pub images: HashMap<Reference, PinnedImage>,
    pub schemas: SchemaInputs,
    pub endpoints: BTreeMap<Address, EndpointPlan>,
    pub archiving: BTreeMap<Name, Archiving>,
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
    pub refusals: Refusals,
}

pub(crate) struct Planner<'project> {
    pub operator: Operator<'project>,
    pub named: &'project Environment,
    pub apps: Apps,
    pub restored: Option<&'project BTreeMap<Name, Release>>,
    pub intended: Option<&'project Intended<'project>>,
    pub bound: NonZero<usize>,
    pub review: Review<'project>,
    pub grants: Grants,
    pub left_alone: BTreeSet<Address>,
}

impl<'project> Planner<'project> {
    fn values(&self) -> Values<'_> { Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names } }

    pub(crate) const fn is_whole(&self) -> bool { self.apps.is_empty() && self.review.restates() }

    pub(crate) fn returned(&self, app: &Name) -> Option<&'project Release> {
        let is_rollback = matches!(self.review, Review::Capture | Review::Direct | Review::Execute(_));
        let is_chosen = self.apps.is_empty() || self.apps.iter().any(|chosen| chosen.name() == app);
        self.restored.filter(|_| is_rollback && is_chosen)?.get(app)
    }

    fn recorded_release(&self, app: &Name) -> Option<&'project Release> { self.restored.or_else(|| Some(&self.intended?.releases))?.get(app) }

    pub(crate) fn released_image(&self, owner: &Address, image: &Reference) -> Option<PinnedImage> {
        let released = || owner.root().try_as_app_ref().and_then(|app| self.recorded_release(app)?.running.images.values().next().cloned());
        let digest = matches!(self.review, Review::Repair(_)).then(|| released().or_else(|| image.digest()?.parse().ok())).flatten()?;
        Some(PinnedImage::new(image, digest))
    }

    fn promoted(&self) -> impl Iterator<Item = (&'project Name, &'project Release)> { self.intended.into_iter().flat_map(|intended| &intended.promoted) }

    fn is_recorded(&self, owner: &Address) -> bool {
        let is_released = || owner.root().try_as_app_ref().is_some_and(|app| self.recorded_release(app).is_some());
        self.restored.is_some() || matches!(self.review, Review::Recovery(_)) || is_released()
    }

    pub(crate) fn restores(&self, waiting: &WaitingVersion) -> bool {
        let contents = Contents::work(&waiting.request.work);
        let restored = contents.and_then(|contents| self.restored?.get(contents.app.id.name()));
        restored.is_some_and(|release| Some(release.contents.identity) == contents.map(|contents| contents.identity))
    }

    pub(crate) fn selecting(&self) -> Change {
        let chosen = match (self.review.machine(), self.review.recovery()) {
            (Some(cut), _) => cut.workloads.clone(),
            (None, Some(owners)) => owners.iter().filter(|owner| matches!(owner.kind(), Kind::App | Kind::Container | Kind::Daemon)).cloned().collect(),
            (None, None) => self.apps.iter().map(Address::from).collect(),
        };
        Change { chosen: NEBTreeSet::try_from_set(chosen), removed: false }
    }

    pub(crate) fn within(&self, selection: Selection) -> Selection {
        let Some(Cut { machine, workloads, .. }) = self.review.machine() else { return selection };
        let needed = selection.0.into_iter().filter(|_| !workloads.is_empty());
        let chosen = [machine.into(), scheduling::proxy(machine)].map(|address| (address, Member { role: Role::Included, because: BTreeSet::from([Reason::Chosen]) }));
        Selection(needed.chain(chosen).collect())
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
            Some(app) if self.promoted().next().is_some() => Err(DeploymentError::from(Unpromotable::Unstarted).at(app)),
            _ => {
                self.apps.extend(additional.into_iter().cloned());
                Ok(())
            }
        }
    }

    // --- [STATE]

    async fn recorded(&self) -> Result<Result<Snapshot, DeploymentError>, DeploymentError> {
        let stored = match self.review.expected() {
            Some(expected) => Ok(expected.clone()),
            None => self.operator.state().await,
        };
        if let Ok(state) = &stored {
            lost_machine::Awaited::of(state).require_store(self.named)?;
            if let Some(saved) = self.review.saved() {
                saved.admit(self.operator.document, self.operator.host, state).await?;
            }
        }
        Ok(stored)
    }

    fn candidates(&self, state: Option<&Snapshot>) -> Result<Intent, DeploymentError> {
        let candidates = placement(self.operator.document, self.named, &state.map_or_default(Snapshot::native))?;
        if let Some(state) = state {
            lost_machine::require_placement(state, self.named, &candidates.resources.instances)?;
        }
        Ok(candidates)
    }

    // --- [GRANTS]

    async fn lending(&mut self, accepted: &Placement, known: &Snapshot, inventory: &mut Inventory) -> Result<BTreeMap<Address, Grant<Backends>>, DeploymentError> {
        let connectivity = Connectivity::new((self.operator.document, self.named, &self.operator.project), (accepted, known, &*inventory), |_| None);
        self.grants = core::mem::take(&mut self.grants).located(&connectivity);
        let declaration = self.grants.declaration(&self.operator, &connectivity, Scope::everything());
        let lent = self.grants.observed(known, &declaration).await?;
        if self.review.restates() && !matches!(self.review, Review::Drift) {
            inventory.failures.extend(declaration.stranded(&lent.grants).into_iter().map(|(object, users)| {
                refused(&object, format!("is in use by {}, and no public route leads to it in this definition. Keep its route until they let go", users.iter().format(" and ")))
            }));
            let ended = yielding_borrowers(&lent.grants).into_iter().filter(|(object, _)| !accepted.dependencies.declares(object));
            inventory.notes.extend(ended.map(|(object, users)| Note::YieldingUse { object, users }));
            inventory.notes.extend(pool_users(&lent.grants).into_iter().map(|(database, consumers)| Note::SharedPooler { database, consumers }));
            inventory.notes.extend(consumers(&lent.grants, |_, lease| lease.permit == Permit::Revoked).into_iter().map(|(object, consumers)| Note::RevokedGrant { object, consumers }));
        }
        Ok(lent.grants)
    }

    // --- [EVIDENCE]

    fn returning(&self, database: &Address) -> Option<String> { self.returned(database.root().try_as_app_ref()?)?.contents.schema(database).map(str::to_owned) }

    async fn relaying(&self, mut placement: Placement) -> Result<Placement, DeploymentError> {
        if self.operator.document.state.is_some() && placement.relays.values().any(BTreeSet::is_empty) {
            let fleet = Fleet::open(self.operator.store().await?.environment(self.named.id.name())).await?;
            let enrollment = fleet.read().await?;
            let controllers = fleet.members(&enrollment).map(|(machine, _)| machine).filter(|machine| self.named.machines.iter().any(|declared| declared.id == **machine));
            let controllers = controllers.cloned().collect::<BTreeSet<_>>();
            placement.relays.values_mut().filter(|on| on.is_empty()).for_each(|on| on.clone_from(&controllers));
        }
        Ok(placement)
    }

    fn unsaved_images(&self, placement: &Placement) -> impl Iterator<Item = Note> {
        let built = self.deployed(placement).filter(|app| self.operator.document.registry(self.named).is_none() && !matches!(app.source, Source::Image(_)));
        let alone = built.filter_map(|app| {
            let hosts = placement.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.hosts());
            Some((hosts.unique().exactly_one().ok()?.clone(), [Address::from(&app.id)]))
        });
        grouped::<_, _, BTreeSet<_>>(alone).into_iter().map(|(machine, apps)| Note::UnsavedImages { machine: Address::from(&machine), apps })
    }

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
        let hosted = instances.iter().filter(|instance| instance.hosting.provider().is_some()).map(Instance::address).collect();
        let declared = self.operator.document.declarations(Some(self.named)).into_iter().filter_map(|declaration| {
            let refused = unavailable(&declaration, &hosted)?;
            Some(if declaration.address.kind() == Kind::Container { Refusal { at: declaration.address.into(), ..refused } } else { refused })
        });
        let unstated = self.named.machines.iter().filter(|machine| machine.reach() == Reach::Priced);
        let unstated = unstated.map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"));
        let values = self.values();
        let builds = values.view().apps().filter(|app| self.recorded_release(app.id.name()).is_none()).flat_map(|app| values.build(app));
        let programs = values.programs().chain(builds).flat_map(|program| program.unavailable()).unique();
        let [system, user] = [EngineHome::System, EngineHome::User(Path::new("~"))].map(|home| trust(home, &self.operator.project));
        let folders = [CONTAINER_AUTHORITIES, &system, &user];
        let supplied = instances.iter().flat_map(|instance| {
            let file = |folder: &str| if instance.hosting.provider().is_some() { authority(folder, instance.name()) } else { shared_authority(folder) };
            folders.map(|folder| (file(folder), instance.address()))
        });
        let readers = values.programs().collect_vec();
        let stated = readers.iter().flat_map(Program::authorities).filter_map(|held| Some((held, held.app.address(held.key)?)));
        let stated = stated.flat_map(|(held, request)| folders.map(|folder| (authority_path(folder, held.app, held.key), request.clone())));
        let trusted = supplied.chain(stated).collect::<BTreeMap<_, _>>();
        let displacing = values.view().running().flat_map(|program| program.inputs).filter_map(|Input { at, destination, .. }| {
            let Destination::File(path, _) = destination else { return None };
            let server = trusted.get(path)?;
            Some(at.refuse(format!("programs that connect to `{server}` find its certificate authority at this path. Choose another one")))
        });
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(programs).chain(displacing).collect()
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
        let users = self.images(candidates).filter(|(owner, _)| includes(owner));
        let (known, asked): (Vec<_>, Vec<_>) = users.partition_map(|(owner, image)| match self.released_image(&owner, image) {
            Some(released) => Either::Left((owner, image, released)),
            None => Either::Right((owner, image)),
        });
        let registry = operator.registry()?;
        let instances = &candidates.resources.instances;
        let is_applied = |owner: &Address| includes(owner) && self.is_recorded(owner);
        let declared = || DeclaredSchema::served(instances).chain(ExternalRequest::declared(self.values().view()).filter_map(|bound| bound.schema()));
        let applied = stored.as_ref().ok().map(|state| SchemaInputs::applied(declared().filter(|schema| is_applied(&schema.owner)), state, |database| self.returning(database)));
        let is_unread = stored.is_err();
        let is_captured = |owner: &Address| includes(owner) && (is_unread || !self.is_recorded(owner));
        let read = async |folder: &Path| match self.review.saved().and_then(|saved| saved.files(folder)) {
            Some(files) => Ok(files),
            None => operator.host.read_sql(folder).await,
        };
        let schemas = async {
            let (captured, unread) = SchemaInputs::capture(read, declared().filter(|schema| is_captured(&schema.owner)), self.bound).await;
            (captured.beside(applied.unwrap_or_default()), unread)
        };
        let discovering = join_all(asked.iter().map(|(_, image)| *image).unique().map(async |image| (image, registry.resolve(image).await)));
        let (observed, discovered, (schemas, unread_schemas)) = tokio::join!(Box::pin(Inventory::observe(self, candidates, missing, stored, &concerns)), discovering, schemas);
        let (mut inventory, observed) = observed?;
        let ((platforms, images), failed): ((Vec<_>, Vec<_>), HashMap<_, _>) = discovered.into_iter().partition_map(|(reference, answer)| match answer {
            Ok(found) => Either::Left(((reference.whole(), found.architectures()), (reference.clone(), found.image))),
            Err(error) => Either::Right((reference, Report::new(error).to_string())),
        });
        let unresolved =
            asked.iter().filter_map(|(owner, image)| Some((owner.root(), failed.get(image)?))).unique_by(|(owner, _)| *owner).map(|(owner, reason)| unread(owner.clone(), reason.as_str()));
        let unavailable = self.unavailable(candidates).into_iter().map(DeploymentError::from);
        inventory.failures.extend(unread_schemas.into_iter().map(|(share, error)| error.at(share)).chain(unresolved).chain(unavailable));
        let is_answering = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|on| inventory.machines.get(on.name()).is_some_and(|machine| machine.host.is_some()));
        let stays = |owner: &Address| owner.root().try_as_app_ref().and_then(|app| self.recorded_release(app)).is_none_or(|release| release.running.images.keys().all(is_answering));
        let moving = known.iter().filter(|(owner, ..)| !stays(owner)).unique_by(|(_, image, _)| *image).map(async |(_, image, released)| {
            let offered = registry.resolve(&released.reference).await;
            let offered = offered.inspect_err(|error| tracing::warn!(%image, error = %Report::new(error), "could not read which machines a released image runs on"));
            Some((image.whole(), offered.ok()?.architectures()))
        });
        inventory.platforms = join_all(moving).await.into_iter().flatten().chain(platforms).collect();
        let images = known.into_iter().map(|(_, image, released)| (image.clone(), released)).chain(images).collect();
        let (repository, project) = (document.registry(self.named).map(AsRef::as_ref), operator.project.clone());
        let builders = Builders { document, environment: self.named, host: operator.host, accounts: operator.accounts.clone(), opened: Mutex::default(), members: OnceLock::new() };
        let builds = Builds { registry, repository, document, project, builders, sources: None, values: BTreeMap::new(), artifacts: BTreeMap::new() };
        Ok((inventory, Artifacts { recovered: None, builds, images, schemas, endpoints: BTreeMap::new(), archiving: BTreeMap::new() }, observed))
    }

    async fn compare(
        &self,
        inventory: &mut Inventory,
        machines: &BTreeMap<Name, Reached>,
        (schemas, state): (&SchemaInputs, Option<&Snapshot>),
        includes: impl Fn(&Address) -> bool,
    ) -> (Vec<DesiredChange>, BTreeMap<Address, EndpointPlan>) {
        let values = self.values();
        let requests = ExternalRequest::declared(values.view()).filter(|bound| includes(&bound.address.root().clone().into())).collect_vec();
        let compared = {
            let addresses = MachineAddresses { environment: self.named, grants: &self.grants, inventory: &*inventory, machines };
            let addresses = &addresses;
            let comparing = requests.iter().map(async |bound| {
                let Some(state) = state.filter(|_| bound.reconciled().is_some() && !schemas.is_unread(&bound.address)) else { return Ok(None) };
                if self.is_recorded(&bound.address) {
                    let returning = self.returning(&bound.address).map(async |version| bound.require_version(values, addresses, &version).await);
                    return OptionFuture::from(returning).await.transpose().map(|_| None);
                }
                let docker = self.operator.docker(None, state).await?;
                Box::pin(bound.compare(values, addresses, (&docker, &self.operator.project.namespace), (schemas, state))).await.map(Some)
            });
            let compared = join_all(comparing).await;
            iter::zip(&requests, compared).map(|(bound, compared)| (bound, bound.describe(values, addresses).ok(), compared)).collect_vec()
        };
        let changes = compared.into_iter().map(|(bound, shown, compared)| {
            let (plan, observation) = compared
                .unwrap_or_else(|error: DeploymentError| {
                    inventory.failures.push(error.at(bound.address.clone()));
                    None
                })
                .unzip();
            inventory.observations.extend(observation.map(|observation| (bound.address.clone(), observation)));
            let is_known = state.is_some_and(|state| matches!(state.work(&bound.address), Some(Work::Endpoint(_))));
            let change = bound.change(values.view(), shown.as_ref(), schemas);
            let intent = if is_known || bound.reconciled().is_some() { DesiredAction::Recorded } else { change.intent };
            let change = (!self.is_recorded(&bound.address)).then_some(DesiredChange { intent, ..change });
            (change, plan.map(|plan| (bound.address.clone(), plan)))
        });
        let (changes, plans): (Vec<_>, Vec<_>) = changes.unzip();
        (changes.into_iter().flatten().collect(), plans.into_iter().flatten().collect())
    }

    async fn read_archives(&self, run: &Run, inventory: &mut Inventory, candidates: &Intent, state: &Snapshot) {
        let Some(original) = self.review.original() else { return };
        let (branched, loaded) = candidates.resources.instances.iter().partition::<Vec<&Instance<_>>, _>(|instance| instance.hosting.provider().is_some());
        let owners = loaded.into_iter().flat_map(|instance| &instance.shares).filter(|share| !share.is_read()).map(|share| &share.owner);
        let requests = original.document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
        let copied = requests.filter(|(.., request)| request.is_copied()).map(|(app, key, request)| request.address(&app.id, key)).collect::<BTreeSet<_>>();
        let resources = owners.filter(|owner| matches!(owner.kind(), Kind::Database | Kind::Kv | Kind::Bucket)).cloned().collect::<BTreeSet<_>>();
        let archived = resources.iter().filter(|owner| branched.is_empty() || copied.contains(*owner)).cloned().collect::<BTreeSet<_>>();
        let archives = Box::pin(original.archives(run, self.operator.host, &archived, state)).await;
        let Some(copies) = inventory.settle(Segment::Backup, archives) else { return };
        let is_starting = !copies.is_empty() || !branched.is_empty() && !Original::is_filled(state);
        let empty = resources.iter().filter(|owner| is_starting && !copies.contains_key(*owner));
        inventory.notes.extend(empty.map(|owner| Note::WithoutData { owner: owner.clone(), environment: original.environment.clone() }));
        inventory.copies = copies;
    }

    fn branch_archives(&self, inventory: &mut Inventory, candidates: &Intent, state: &Snapshot) {
        let Some(original) = self.review.original().filter(|_| !Original::is_filled(state)) else { return };
        let hosted = candidates.resources.instances.iter().filter_map(|instance| Some((instance, &inventory.managed.get(instance.name())?.configuration)));
        let branches = hosted.clone().filter_map(|(_, configuration)| configuration.branch.as_ref());
        let copies = branches.flat_map(ServerBranch::copies).map(|(owner, copied)| (owner.clone(), copied)).collect::<BTreeMap<_, _>>();
        let databases = hosted.flat_map(|(instance, _)| &instance.shares).map(|share| &share.owner).filter(|owner| owner.kind() == Kind::Database && state.work(owner).is_none());
        let empty = databases.filter(|owner| !copies.contains_key(*owner)).map(|owner| Note::WithoutData { owner: owner.clone(), environment: original.environment.clone() }).collect::<Vec<_>>();
        inventory.notes.extend(empty);
        inventory.copies.extend(copies);
    }

    async fn unattended(&self, candidates: &Intent, state: &Snapshot, concerns: impl Fn(&Subject) -> bool) -> Result<impl Iterator<Item = Note>, DeploymentError> {
        let (named, Resources { daemons, containers, instances, .. }) = (self.named, &candidates.resources);
        let concerns = |owner: Address| concerns(&Subject::Declared(owner));
        let has_workloads = candidates.processes.iter().any(|process| process.trigger.is_deferred() && concerns((&process.process).into()))
            || daemons.iter().any(|daemon| daemon.schedule.is_some() && concerns((&daemon.id).into()))
            || containers.iter().any(|container| container.run == zirbana::container::Run::Manual && concerns((&container.id).into()));
        let has_alerts = monitoring::enabled(named)
            && (named.backup.as_ref().is_some_and(|backup| backup.schedule.is_some())
                || named.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some())
                || instances.iter().flat_map(|instance| &instance.shares).any(|share| share.kind.messages().next().is_some()));
        let is_watched = |stated: &Override| stated.rollout.as_ref().is_some_and(|strategy| strategy.bake.is_some());
        let is_ranged = |rule: &&Place| matches!(rule.replicas, Replicas::Autoscale(_));
        let fails_over = |standbys: Standbys| standbys.failover() != Failover::Manual;
        let declared = [
            (Unattended::Workloads, has_workloads),
            (Unattended::Rollouts, named.overrides.iter().any(|stated| is_watched(stated) && concerns((&stated.app).into()))),
            (Unattended::Autoscaling, named.place.iter().filter(is_ranged).filter_map(|rule| rule.workload.declared()).any(|workload| concerns(workload.clone()))),
            (Unattended::Pools, self.is_whole() && !named.machine_pools.is_empty()),
            (Unattended::Recovery, self.is_whole() && !named.machines.is_empty() && named.recovery.automatic().is_some()),
            (Unattended::Failover, named.instances.iter().any(|instance| instance.standbys.is_some_and(fails_over) && concerns((&instance.id).into()))),
            (Unattended::Alerts, has_alerts),
        ];
        let work = declared.into_iter().filter(|(_, is_declared)| *is_declared).map(|(work, _)| work).collect::<BTreeSet<_>>();
        let certificates = state.renewal_windows(named, &candidates.routes);
        let asking = (self.operator.document.state.is_some() && !(work.is_empty() && certificates.is_empty())).then(async || {
            let store = self.operator.store().await?;
            Ok::<_, DeploymentError>(crate::state::controllers::installed(&store.environment(named.id.name())).await?)
        });
        let is_attended = OptionFuture::from(asking).await.transpose()?.unwrap_or_default();
        let renewals = (!certificates.is_empty()).then_some(Note::CertificateRenewals { certificates, is_attended });
        Ok((!is_attended && !work.is_empty()).then_some(Note::WithoutController { work }).into_iter().chain(renewals))
    }

    fn draft(&self, candidates: &Intent, (placement, state): (Option<&Placement>, Option<&Snapshot>), machines: &BTreeMap<Name, Reached>, mut inventory: Inventory, artifacts: &Artifacts<'_>) -> Plan {
        let declared = (self.operator.document, self.named);
        let addresses = MachineAddresses { environment: self.named, grants: &self.grants, inventory: &inventory, machines };
        let connectivity = placement.zip(state).map(|(accepted, known)| Connectivity::new((declared.0, declared.1, &self.operator.project), (accepted, known, &inventory), |_| None));
        let inputs = match (&connectivity, state) {
            (Some(connectivity), _) => values::placed(self.values(), connectivity, addresses),
            (None, Some(_)) => values::inputs(self.values(), |_| nev![Box::new(Unstarted) as Box<dyn Suppliers>]),
            (_, None) => values::inputs(self.values(), |_| nev![Box::new(Unread) as Box<dyn Suppliers>]),
        };
        let paths = connectivity.as_ref().map_or_default(Connectivity::caller_paths);
        inventory.notes.extend(Note::unencrypted(&paths, inventory.overlay.as_deref()));
        inventory.paths = paths;
        let images = artifacts.images.values();
        match placement {
            Some(accepted) => Plan::named(declared, accepted, images, inventory, inputs),
            None => Plan::unplaced(declared, candidates, images, inventory, inputs),
        }
    }

    // --- [ARTIFACTS]

    pub(crate) fn fetched(&self, placement: &Placement) -> impl Iterator<Item = &'project App> {
        let runs = self.review.machine().into_iter().flat_map(|cut| placement.processes.iter().filter(move |run| run.on.hosts().any(|on| on == cut.machine)));
        let apps = runs.map(|run| &run.process.app).collect::<BTreeSet<_>>();
        self.operator.document.apps.iter().filter(move |app| apps.contains(&app.id))
    }

    fn releasing(&self, placement: &Placement, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> impl Iterator<Item = &'project App> {
        self.deployed(placement).chain(self.fetched(placement)).filter(move |app| !waiting.contains_key(&Address::from(&app.id)))
    }

    pub(crate) fn unbuildable(&self, placement: &Placement) -> BTreeMap<Address, BTreeSet<MissingImport>> {
        let (missing, values) = (self.grants.missing(placement), self.values());
        let apps = self.operator.document.apps.iter().filter(|app| self.recorded_release(app.id.name()).is_none());
        let unbuildable = apps.filter_map(|app| {
            let address = Address::from(&app.id);
            let absent = missing.get(&address)?;
            let programs = self.operator.document.built_apps(app).into_iter().flat_map(|app| values.build(app));
            let suppliers = programs.flat_map(|program| program.fields().map(|field| field.supplier).collect::<Vec<_>>());
            let read = suppliers.filter_map(|supplier| if let Supplier::Granted(contract) = supplier { Some(contract) } else { None }).collect::<BTreeSet<_>>();
            let needed = absent.iter().filter(|import| read.contains(&import.contract)).cloned().collect::<BTreeSet<_>>();
            (!needed.is_empty()).then(|| (address.child(Segment::Artifacts), needed))
        });
        unbuildable.collect()
    }

    fn origin(&self, app: &App) -> Origin<'project> {
        let reviewed = || self.review.saved().and_then(|saved| saved.inputs_of(app.id.name())).map_or(Origin::Source, Origin::Reviewed);
        let promoted = || self.promoted().find(|(promoted, _)| *promoted == app.id.name()).map(|(_, release)| Origin::Promoted(release));
        self.recorded_release(app.id.name()).map(Origin::Release).or_else(promoted).unwrap_or_else(reviewed)
    }

    async fn build(
        &self,
        builds: &mut Builds<'project>,
        apps: impl Iterator<Item = &'project App>,
        accepted: &Placement,
        inventory: &Inventory,
        (machines, state): (&BTreeMap<Name, Reached>, Option<&Snapshot>),
    ) -> Vec<DeploymentError> {
        let (operator, review, is_image) = (&self.operator, self.review, |app: &App| matches!(app.source, Source::Image(_)));
        let engine = |name: &Name| machines.get(name).and_then(|machine| machine.engine.as_ref()).map(|engine| (&engine.docker, &engine.daemon.platform));
        let hosts = |app: &App| {
            let on = accepted.processes.iter().filter(|placed| placed.process.app == app.id).flat_map(|placed| placed.on.hosts()).map(Id::name).unique();
            on.map(|name| (name, engine(name))).collect::<Vec<_>>()
        };
        let (released, built): (Vec<_>, Vec<_>) = apps.map(|app| (app, self.origin(app))).partition_map(|(app, origin)| match origin {
            Origin::Release(release) => Either::Left((app, release)),
            Origin::Lost(_) | Origin::Promoted(_) | Origin::Reviewed(_) | Origin::Source => Either::Right((app, origin)),
        });
        let placed = released.iter().map(|&(app, release)| (app.id.name(), release, hosts(app).into_iter().filter(|_| !is_image(app)).map(|(on, _)| on).collect()));
        let (lost, unrestored) = Box::pin(builds.restore(placed, engine, |machine| platform(inventory, machine), self.bound)).await;
        let unbuildable = self.unbuildable(accepted);
        let is_buildable = |app: &App| !unbuildable.contains_key(&Address::from(&app.id).child(Segment::Artifacts));
        let rebuilt = released.into_iter().filter_map(|(app, _)| Some((app, Origin::Lost(lost.get(app.id.name())?))));
        let origins = built.into_iter().filter(|(app, _)| !is_image(app) && is_buildable(app)).chain(rebuilt).collect::<Vec<_>>();
        let origin = |app: &Name| origins.iter().find(|(built, _)| built.id.name() == app).map_or(Origin::Source, |&(_, origin)| origin);
        let is_captured = |app: &App| review.saved().is_none() || !matches!(origin(app.id.name()), Origin::Source);
        let reading = self.named.machines.iter().filter(|machine| self.named.builds.reserves(machine)).find_map(|machine| engine(machine.id.name()));
        let (built, unresolved): (Vec<_>, Vec<_>) = origins.iter().map(|&(app, _)| app).partition_map(|app| {
            let on = hosts(app);
            let (known, unread): (Vec<_>, BTreeSet<_>) = on.iter().partition_map(|&(name, held)| {
                let known = held.map(|(_, platform)| platform.clone()).or_else(|| platform(inventory, name));
                known.map_or_else(|| Either::Right(name.clone()), Either::Left)
            });
            let platforms = match (NEVec::try_from_vec(known), unread.is_empty()) {
                _ if !is_captured(app) => Err(Deferral::Review),
                (_, false) => Err(Deferral::Platform(unread)),
                (known, true) => known.ok_or(Deferral::Cluster),
            };
            let engine = if builds.builders.are_declared() { reading } else { on.iter().find_map(|&(_, held)| held).or_else(|| machines.keys().find_map(engine)) };
            match BuildValues::resolve(self.values(), app, |_| MachineAddresses { environment: self.named, grants: &self.grants, inventory, machines }) {
                Ok(values) => Either::Left((app, values, platforms, engine)),
                Err(error) => Either::Right((app.id.name().clone(), error)),
            }
        });
        let current = origins.iter().filter_map(|(app, _)| Some((app.id.name().clone(), Release::read(state?.record(&Address::from(&app.id).child(Segment::Release))?.current.as_ref()?)?)));
        let current = current.collect::<BTreeMap<_, _>>();
        let standing = origins.iter().filter_map(|(app, _)| Some((app.id.name(), current.get(app.id.name())?, hosts(app).into_iter().map(|(on, _)| on).collect())));
        let standing = Box::pin(builds.serving(standing, engine, |machine| platform(inventory, machine), self.bound)).await;
        let serving = |app: &Name| Some(ServingImage { inputs: current.get(app)?.running.inputs.as_ref()?, images: standing.get(app) });
        let engine_of = |machine: &Name| engine(machine).map_or_else(|| MachineEngine::Awaited(platform(inventory, machine)), |(docker, _)| MachineEngine::Answering(docker.clone()));
        let failed = Box::pin(builds.plan(operator.host, built, (origin, serving, matches!(review, Review::Capture)), engine_of, self.bound)).await;
        unrestored.into_iter().chain(unresolved).chain(failed).map(|(app, error)| error.at(Segment::App(app))).collect()
    }

    // --- [CHANGES]

    fn contents(&self, placement: &Placement, artifacts: &Artifacts<'_>, state: &Snapshot, key: &SecretString) -> Result<BTreeMap<Name, Contents>, DeploymentError> {
        let digests = artifacts.schemas.digests().collect::<Vec<_>>();
        let waiting = replacement::writers(state, &placement.dependencies);
        let contents = self.releasing(placement, &waiting).map(|app| {
            let supplied = (self.values(), self.grants.receipts(&(&app.id).into()));
            let contents = match self.recorded_release(app.id.name()) {
                Some(release) => release.contents.supplied(state.app_generations(self.values(), app, &placement.resources.instances), supplied.1),
                None => Contents::new(app, self.named, placement, &digests, &artifacts.builds, supplied, (state, key))?,
            };
            Ok((app.id.name().clone(), contents))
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
        let named = self.named;
        let unplanned = || DeploymentError::Unplanned { name: named.id.name().clone() };
        let initial = match review {
            Review::Delivery { key, .. } => key,
            Review::Execute(saved) => saved.key.as_ref(),
            Review::Direct | Review::Drift | Review::Capture | Review::Preview(_) | Review::Machine(..) | Review::Recovery(_) | Review::Repair(_) | Review::Rotation(..) => None,
        };
        let key = state.key().or_else(|| initial.cloned()).unwrap_or_else(Snapshot::fresh_key);
        let assembled = async {
            let observed = plan.inventory().ok_or_else(unplanned)?;
            let works = boxed(|| resources::works(&self, &placement, observed, &artifacts, artifacts.recovered.as_deref().unwrap_or(state), &key)).await?;
            let contents = self.contents(&placement, &artifacts, state, &key)?;
            let assignment = Assignment { planner: self, placement, machines, works, contents, external };
            let (expected, unread) = boxed(|| rollouts::forecast(&assignment, observed, state)).await?;
            let (refused, answered) = boxed(|| clusters::answers(&assignment, &expected, state)).await;
            plan.expect(expected, refused, unread.into_iter().chain(answered).collect());
            let observed = plan.inventory().ok_or_else(unplanned)?;
            let proposed = Planning::new(&assignment, observed, state, &Refusals::default()).proposed()?;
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
            (true, Some(_)) if lost_machine::Awaited::of(state).is_empty() => restoring(&graph, state),
            (false, Some(_)) if review.machine().is_none() => scope.writing([environment_address()]),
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
                let repository = assignment.operator.document.registry(named);
                let images = artifacts.builds.artifacts.iter().filter_map(|(app, artifact)| {
                    let (capture, image) = match artifact {
                        Artifact::Build { capture, .. } => Some((capture.digest(), None)),
                        Artifact::Image { image, inputs, .. } => Some((inputs.capture.clone(), Some(image.digest.clone()))),
                        Artifact::Copy { .. } | Artifact::Open { .. } | Artifact::Transfer { .. } => None,
                    }?;
                    Some((app.clone(), PlannedImage { repository: repository?.clone(), capture, image }))
                });
                let images = images.collect();
                let executable = boxed(|| Executable::capture(&assignment, &graph, &artifacts.schemas, basis.clone(), (state, images), key.clone())).await?;
                if matches!(review, Review::Delivery { .. }) {
                    executable.bind_schemas(None, &mut artifacts.schemas)?;
                }
                plan.executable = Some(Kept(Box::new(executable)));
                basis
            }
            Review::Direct | Review::Drift | Review::Capture | Review::Preview(_) | Review::Delivery { .. } | Review::Machine(..) | Review::Recovery(_) | Review::Repair(_) | Review::Rotation(..) =>
                Basis::of(state, scope)?,
        };
        plan.note(resizes::notes(named, &graph));
        plan.drift.iter_mut().for_each(|report| report.declarations(&graph, state));
        plan.awaiting_restore = awaiting_restore.into_iter().map(|(address, owners)| (address, owners.into_iter().map(|owner| (owner.into(), Wait::Restore)).collect())).collect();
        let has_server = |pool| named.machines.iter().any(|machine| machine.pool.as_ref() == Some(pool) && state.availability(machine).accepts_work());
        let awaited = artifacts.builds.awaited_pools(&graph).into_iter().filter(|(pool, _)| !has_server(*pool));
        plan.note(awaited.map(|(pool, apps)| Note::OrderedBuilder { pool: Address::from(pool), apps }));
        plan.propose(graph);
        Ok(Proposal { plan, state: Planned::Ready(Box::new(Deployment { assignment, artifacts, reviewed: review.revision(), basis, key, refusals })) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn former<'state>(&'state self, named: &'state Environment) -> impl Iterator<Item = &'state Machine> {
        let server = |machine: &'state Machine| match machine.reach() {
            Reach::Direct(host, login) => Some((host, login.port)),
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => None,
        };
        let recorded = self.declared.iter().flat_map(|declared| &declared.machines);
        recorded.filter(move |held| server(held).is_some() && self.hosts.contains_key(held.id.name()) && named.machines.iter().all(|stated| stated.id != held.id && server(stated) != server(held)))
    }

    pub(crate) fn departed(&self, named: &Environment) -> impl Iterator<Item = Address> {
        let stated = named.machines.iter().map(|machine| &machine.id).chain(named.retire_machines.iter().map(|request| &request.machine)).map(Address::from);
        let direct = self.declared.iter().flat_map(|held| &held.machines).filter(|machine| matches!(machine.reach(), Reach::Direct(..))).map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let is_kept = |volume: VolumeEntry<'_>| volume.named().is_some() || self.services.server(&volume.owner()).is_some() || self.protection(&volume.owner()).is_some();
        let storage = self.volumes.iter().filter_map(|volume| Some((volume, volume.host()?)));
        let storage = storage.filter(|&(volume, on)| !direct.contains(on) || is_kept(volume)).map(|(_, on)| machine_address(on, None));
        let needed = stated.chain(self.former(named).map(|held| Address::from(&held.id))).chain(storage).collect::<BTreeSet<_>>();
        let recorded = self.records.keys().filter(|address| address.kind() == Kind::Machine && self.is_borrowed(address)).cloned();
        let known = self.hosts.keys().map(Address::from).chain(recorded).unique();
        known.filter(move |address| !needed.contains(address) && (self.is_borrowed(address) || self.record(address).is_none_or(Record::is_vacant)))
    }
}

fn restoring(graph: &Graph<Infrastructure>, state: &Snapshot) -> Scope {
    let changed = writes(graph).flat_map(|change| change.part_of.iter().chain([&change.address])).map(|address| match address.segments() {
        [machine @ Segment::Machine(_), Segment::Runtime] => machine.clone().into(),
        _ => claimed(address),
    });
    let unfinished = state.releases.unfinished().map(|(holder, _)| holder.clone());
    Scope::write(changed.chain(unfinished).chain(state.waiting.keys().cloned()).chain([environment_address()]))
        .reading(graph.iter().map(|change| change.address.clone()).chain([Segment::Artifacts.into(), Segment::Backup.into()]))
}

pub(crate) fn platform(inventory: &Inventory, machine: &Name) -> Option<Platform> {
    let architecture = inventory.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
    Some(platforms::new(Os::Linux, architecture.clone(), None))
}

async fn observe<'project>(run: &Run, mut planner: Planner<'project>) -> Result<Proposal<'project>, DeploymentError> {
    let (document, named, review) = (planner.operator.document, planner.named, planner.review);

    // --- [SURVEY]

    let stored = boxed(|| planner.recorded()).await?;
    let recorded = stored.as_ref().ok();
    let left_alone = recorded.filter(|_| review.keeps_versions()).into_iter().flat_map(|state| {
        let refused = state.waiting.iter().filter(|(_, release)| release.refused.is_some() && planner.restores(release)).map(|(app, _)| app.clone());
        state.rolling_apps().map(|app| Address::from(&app)).chain(refused)
    });
    planner.left_alone = left_alone.collect();
    let candidates = planner.candidates(recorded)?;
    let selected = planner.within(candidates.dependencies.select(&planner.selecting(), &Evidence::default())?);
    let whole = planner.is_whole();
    let includes = |routes: &[Addressed], subject: &Subject| whole || resources::includes_subject(&selected, false, (named, routes), subject);
    let surveying = |subject: &Subject| includes(&candidates.routes, subject);
    let (held, accounts, missing) = boxed(|| requirements::deployment(&planner, &candidates, recorded, surveying)).await;
    planner.operator.supplied(held, accounts);
    planner.grants = boxed(|| Grants::read(&planner.operator, recorded)).await;
    let (mut inventory, mut artifacts, Observed { machines, mut state, majors }) = boxed(|| planner.survey(&candidates, stored, missing, surveying)).await?;
    inventory.notes.extend(planner.grants.failure().filter(|_| state.is_some()).map(|failure| Note::UnreadGrants { reason: Report::new(failure).to_string() }));
    if let Some(state) = &state {
        let renames = document.renames(Some(named));
        artifacts.recovered = boxed(|| crate::services::access::surviving(&planner.operator.project, state, &machines, &renames, run.parallel)).await?;
    }
    let mut candidates = match artifacts.recovered.as_deref() {
        Some(recovered) => {
            let resolved = planner.candidates(Some(recovered))?;
            artifacts.schemas.relocate(&resolved.resources.instances);
            resolved
        }
        None => candidates,
    };
    if let Some(saved) = review.saved() {
        saved.bind_schemas(None, &mut artifacts.schemas)?;
    }
    if let Some(state) = &state {
        boxed(|| planner.read_archives(run, &mut inventory, &candidates, state)).await;
    }
    let policy = run.bounded(async || crate::continuity::preflight(&document.backend, named, &planner.operator.accounts).await).await;
    inventory.failures.extend(policy.err().map(|error| error.at(&named.id)));
    let archiving = run.bounded(async || crate::continuity::archiving::admitted(&document.backend, named, &candidates.resources.instances, &planner.operator.accounts).await).await;
    match archiving {
        Ok(archiving) => artifacts.archiving = archiving,
        Err(error) => inventory.failures.push(error.at(&named.id)),
    }
    let watched = monitoring::requirements(named, &planner.operator.held).chain(monitoring::heartbeat_prerequisite(named));
    inventory.failures.extend(watched.map(|error| error.at(&named.id)));
    let concerns = |subject: &Subject| includes(&candidates.routes, subject);
    if let Some(state) = &state {
        inventory.notes.extend(boxed(|| planner.unattended(&candidates, state, concerns)).await?);
    }
    for (instance, latest) in iter::zip(&mut candidates.resources.instances, majors) {
        if let Hosting::Provider { major, .. } = &mut instance.hosting {
            *major = latest;
        }
    }

    // --- [PLACEMENT]

    let evidence = artifacts.recovered.as_deref().or(state.as_ref());
    let assigned = match boxed(|| inventory.assign(&planner, &candidates, evidence, &machines, run.deadline())).await {
        Some(accepted) => Some(run.bounded(async || planner.relaying(accepted).await).await?),
        None => None,
    };
    if let Some(accepted) = &assigned {
        inventory.notes.extend(planner.unsaved_images(accepted));
        let controlled = run.bounded(async || sanitized::require_controllers(&planner.operator, named, &accepted.resources.instances).await).await;
        inventory.unscheduled = inventory.unscheduled.or(crate::continuity::schedule::isolation(named, accepted).and(controlled).err());
    }

    // --- [OBSERVATION]

    if let Some((accepted, known)) = assigned.as_ref().zip(evidence) {
        let lent = boxed(|| planner.lending(accepted, known, &mut inventory)).await?;
        artifacts.recovered.as_deref_mut().into_iter().chain(&mut state).for_each(|known| known.grants.clone_from(&lent));
    }
    let baseline = state.as_ref().filter(|_| review.reports_drift());
    baseline.into_iter().for_each(|state| inventory.configure(&planner, assigned.as_ref(), &machines, state));
    let evidence = artifacts.recovered.as_deref().or(state.as_ref());
    if let Some(known) = evidence {
        let answering = known.services.instances.keys().filter_map(|server| {
            let environments = known.leases_on(server).map(|(consumer, _)| consumer.clone()).collect::<BTreeSet<_>>();
            (!environments.is_empty()).then(|| Note::SharedServer { server: known.services.address(server), environments })
        });
        inventory.notes.extend(answering);
    }
    let left = state.as_ref().and_then(|state| state.leaving(named));
    inventory.notes.extend(left.map(|policy| Note::LeftStore { store: policy.store.to_string(), prefix: archive_prefix(&document.backend, named.id.name()) }));
    let delegated = certificates::delegated(named, &candidates.routes).into_iter().filter(|(hostname, _)| evidence.is_none_or(|known| known.certified(hostname).is_none()));
    inventory.notes.extend(delegated.map(|(hostname, records)| Note::DelegatedName { hostname: hostname.clone(), records }));
    let placed = assigned.as_ref().zip(evidence);
    let exchanging = placed.map(async |(accepted, known)| {
        let is_running = |server: &Name| {
            let (unit, engine) = (planner.operator.project.container_name(server), known.writer(server).ok().and_then(|held| machines.get(held.machine?.name())?.engine.as_ref()));
            known.is_hosted(server) || engine.is_some_and(|engine| engine.observed.containers.iter().any(|held| held.name == unit.as_str() && held.is_running()))
        };
        let read = boxed(|| MessageExchange::read(&planner.operator, run, &accepted.resources.instances, (known, known.into()), is_running)).await;
        boxed(|| read.placed(accepted).reviewed(&planner.operator, run, known.into())).await
    });
    let connectivity = placed.map(|(accepted, known)| Connectivity::new((document, named, &planner.operator.project), (accepted, known, &inventory), |_| None));
    let reviewing = async {
        let exchange = OptionFuture::from(exchanging).await.unwrap_or_default();
        let serving = placed
            .filter(|_| !matches!(review, Review::Recovery(_)))
            .map(|(accepted, known)| boxed(|| servers(&planner, accepted, &machines, (&artifacts.schemas, &artifacts.archiving), (known, &exchange))));
        let supervising = connectivity.as_ref().map(|connectivity| boxed(|| supervised(&planner, (connectivity, &exchange), &machines)));
        let (served, units) = tokio::join!(OptionFuture::from(serving), OptionFuture::from(supervising));
        let relays = connectivity.iter().flat_map(|connectivity| named.machines.iter().map(move |machine| (connectivity, &machine.id)));
        let undelivered = relays.flat_map(|(connectivity, machine)| RelayHost { exchange: &exchange, connectivity, machine }.undelivered()).collect::<Vec<_>>();
        (exchange, served, units, undelivered)
    };
    let hosting = placed.map(|(accepted, known)| {
        let managing = move |subject: &Subject| whole || resources::includes_subject(&accepted.selection, true, (named, &accepted.routes), subject);
        boxed(|| providers(&planner, (accepted, known, &inventory), managing))
    });
    let subjects = drift::Subjects::new(&planner, &candidates, (assigned.as_ref(), &selected));
    let comparing = baseline.map(|state| boxed(|| subjects.read(&machines, state)));
    let sharing = connectivity.as_ref().filter(|_| baseline.is_some()).map(|connectivity| boxed(|| filesystems::observe(connectivity, &machines, planner.bound)));
    let hosting = Box::pin(async { tokio::join!(OptionFuture::from(hosting), OptionFuture::from(sharing)) });
    let (reviewing, comparing) = (Box::pin(reviewing), OptionFuture::from(comparing));
    let admits_operator = evidence.is_some_and(|known| messaging(&known.services).any(|database| known.is_hosted(&database.instance)));
    let ((exchange, served, units, undelivered), (hosted, shared), compared) = if admits_operator {
        let (hosted, compared) = tokio::join!(hosting, comparing);
        (reviewing.await, hosted, compared)
    } else {
        tokio::join!(reviewing, hosting, comparing)
    };
    inventory.read(shared.unwrap_or_default());
    if let Some((served, known)) = served.zip(evidence) {
        inventory.serve(served, &artifacts.schemas, known);
    }
    inventory.supervise(units.unwrap_or_default());
    inventory.notes.extend(undelivered);
    if let Some(known) = evidence {
        inventory.relate(exchange, known, concerns);
    }
    if let Some((hosted, known)) = hosted.zip(evidence) {
        inventory.manage(hosted, known);
        planner.branch_archives(&mut inventory, &candidates, known);
    }
    if let Some(state) = &state {
        let workloads =
            Workloads { project: &planner.operator.project, apps: &document.apps, intent: &candidates, placement: assigned.as_ref(), machines: &machines, clusters: &inventory.contents, state };
        let observed = workloads.observations(|machine| inventory.is_silent(machine));
        inventory.observations.extend(observed);
    }
    if let Some(known) = evidence {
        inventory.depart(&planner, &candidates, known);
    }

    // --- [PLAN]

    let basis = state.as_ref().and_then(|state| inventory.settle(&named.id, state.fingerprint()));
    let excluded = inventory.excluded_operators().next().is_some();
    if let Some(accepted) = assigned.as_ref().filter(|_| !excluded && !inventory.is_blocked() && !matches!(review, Review::Drift)) {
        planner.include_dependencies(accepted)?;
        let waiting = state.as_ref().map_or_default(|state| replacement::writers(state, &accepted.dependencies));
        let built = planner.releasing(accepted, &waiting);
        let failed = boxed(|| planner.build(&mut artifacts.builds, built, accepted, &inventory, (&machines, state.as_ref()))).await;
        inventory.failures.extend(failed);
    }
    if let Some(intended) = planner.intended {
        inventory.failures.extend(changed_schemas(&intended.promoted, artifacts.schemas.digests()));
    }
    let comparing = boxed(|| planner.compare(&mut inventory, &machines, (&artifacts.schemas, state.as_ref()), |app| concerns(&Subject::Declared(app.clone()))));
    let (external, endpoints) = comparing.await;
    artifacts.endpoints = endpoints;
    let view = View { document, environment: Some(named) };
    inventory.notes.extend(ExternalRequest::declared(view).flat_map(|bound| {
        bound
            .refused_tasks()
            .map(|(task, _)| match bound.reconciled() {
                Some(_) => Note::LeftOutSeed { task, endpoint: bound.address.clone() },
                None => Note::ReadOnlyTask { task, endpoint: bound.address.clone() },
            })
            .collect_vec()
    }));
    let partitioned = ExternalRequest::declared(view).filter_map(|bound| Some((bound.reconciled()?.structure.as_ref()?.partitioned(), bound.address)));
    let partitioned = partitioned.filter(|(partitions, _)| !partitions.is_empty());
    inventory.notes.extend(partitioned.map(|(partitions, endpoint)| Note::PartitionsByApply { endpoint, tables: partitions.keys().map(ToString::to_string).collect() }));
    let unapplied = grouped::<_, _, BTreeSet<_>>(view.unapplied().map(|(database, field)| (database, [field.to_owned()])));
    inventory.notes.extend(unapplied.into_iter().map(|(database, fields)| Note::KeptSchema { database, fields }));
    let reporting = review.reports_drift().then(async || {
        let subjects = drift::Subjects::new(&planner, &candidates, (assigned.as_ref(), &selected));
        boxed(|| subjects.report(&inventory, state.as_ref(), compared.unwrap_or_default())).await
    });
    let drift = OptionFuture::from(reporting).await;
    let imports = assigned.as_ref().map_or_default(|accepted| planner.grants.contracts(accepted));
    inventory.notes.extend(Note::unencrypted_imports(&imports));
    let mut plan = planner.draft(&candidates, (assigned.as_ref(), evidence), &machines, inventory, &artifacts);
    plan.drift = drift;
    plan.imports = imports;
    plan.record_inputs(basis, &artifacts.builds, &artifacts.schemas);
    let Some(state) = state.filter(|_| basis.is_some()) else { return Ok(Proposal { plan, state: Planned::Blocked }) };
    match assigned {
        _ if excluded && !plan.backup_unavailable() => Ok(Proposal { plan, state: Planned::Opening(Box::new(Opening { planner, ingress: named.public_ingress(&candidates.routes), state })) }),
        Some(placement) if !excluded && plan.inventory().is_some_and(|reviewed| !reviewed.is_blocked()) => boxed(|| planner.propose(plan, (artifacts, external), placement, machines, &state)).await,
        _ => Ok(Proposal { plan, state: Planned::Blocked }),
    }
}

pub async fn inspect(run: &Run, document: &Document, environment: &Name, apps: &Apps, host: &Host, saves: bool) -> Result<Plan, DeploymentError> {
    let intended = Intended::read(run, document, environment, host).await?;
    Ok(Proposal::planned(run, &intended, apps, host, if saves { Review::Capture } else { Review::Direct }).await?.plan)
}

pub(crate) async fn drift(run: &Run, document: &Document, name: &Name, host: &Host) -> Result<drift::Report, DeploymentError> {
    let intended = Intended::read(run, document, name, host).await?;
    let proposal = Proposal::planned(run, &intended, &Apps::new(), host, Review::Drift).await?;
    proposal.plan.drift.ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use executable::Executable;
pub(crate) use executable::{seal, unseal};
pub use intended::Intended;
