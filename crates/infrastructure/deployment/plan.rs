use core::fmt;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, nev};
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use serde::Serialize;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{Failover, Place, Replicas, Standbys};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::overrides::Override;
use zirbana::program::{Destination, Input};
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedAddress, Segment};
use zirbana::values::Supplier;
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
use zirbana_provisioning::desired;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::record::Record;
use zirbana_registry::PinnedImage;
use zirbana_state::Scope;
use zirbana_state::exchange::Permit;
use zirbana_state::records::{Fingerprint, Revision};

use crate::DeploymentError;
use crate::accounts::requirements::Missing;
use crate::application::artifacts::{ImagePlan, ImageRequest, Origin};
use crate::application::builders::{Builders, Engines};
use crate::application::image::Builds;
use crate::application::observation::Workloads;
use crate::changes::comparison::Difference;
use crate::changes::writes;
use crate::continuity::{Coverage, lost_machine, schedule, writers};
use crate::definition::disclosure::Kept;
use crate::definition::target::{Apps, placement, unavailable};
use crate::definition::values::{Program, Suppliers, Unstarted, authority_path};
use crate::errors::refused;
use crate::grants::{Grants, consumers, imports::Absence, pool_users, yielding_borrowers};
use crate::host::boxed;
use crate::host::paths::EngineHome;
use crate::machines::daemons::trust;
use crate::machines::filesystems;
use crate::machines::hosts::Reached;
use crate::network::connectivity::Connectivity;
use crate::observation::monitoring;
use crate::operator::{Context, Operator};
use crate::plan::graph::{Assignment, Planning, Proposed, Refusals};
use crate::plan::inventory::{Findings, Inventory, Unresolved, rollout, unread};
use crate::plan::notes::{Note, Unattended};
use crate::plan::report::Plan;
use crate::plan::resources::Works;
use crate::plan::values::{MachineAddresses, Unread};
use crate::releases::Terms;
use crate::releases::machines::resizes;
use crate::releases::redeployment::{RedeploymentError, changed_schemas};
use crate::services::external::ExternalRequest;
use crate::services::hosted;
use crate::services::postgres::queues::exchange::{MessageExchange, messaging};
use crate::services::postgres::queues::relays::RelayHost;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::controllers::{Fleet, installed};
use crate::state::copies::{CopiedResource, CopySource, DataCopy};
use crate::state::release::{Contents, Release, WaitingVersion};
use crate::state::volumes::VolumeEntry;
use crate::state::work::branches::ServerBranch;
use crate::state::work::steps::StepKind;
use crate::state::work::{Disclosed, Infrastructure, Work};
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
mod requirements;
pub(crate) mod resources;
pub mod rollouts;
pub mod values;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEWS]

#[derive(Clone, Copy)]
pub struct Review<'plan> {
    pub(crate) extent: Extent<'plan>,
    pub(crate) purpose: Purpose<'plan> = Purpose::Release,
    pub(crate) original: Option<Original<'plan>> = None,
}

impl fmt::Debug for Review<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Review").finish_non_exhaustive() }
}

impl<'plan> From<&'plan Apps> for Review<'plan> {
    fn from(apps: &'plan Apps) -> Self { Self { extent: Extent::Apps(apps), .. } }
}

impl Default for Review<'_> {
    fn default() -> Self { const { &Apps::new() }.into() }
}

impl<'plan> Review<'plan> {
    pub const fn saving(self) -> Self { Self { purpose: Purpose::Save, ..self } }

    pub(crate) fn machine(self) -> Option<Cut<'plan>> { self.extent.try_as_machine() }

    pub(crate) fn workloads(self) -> Option<&'plan BTreeSet<Address>> { self.extent.try_as_workloads() }

    pub(crate) const fn saved(self) -> Option<&'plan Executable> { if let Purpose::Execute(saved) = self.purpose { Some(saved) } else { None } }

    pub(crate) const fn restates(self) -> bool { matches!(self.extent, Extent::Apps(_)) }

    pub(crate) const fn restores(self) -> bool { matches!(self.purpose, Purpose::Restore(_)) }

    pub(crate) const fn is_repair(self) -> bool { matches!(self.purpose, Purpose::Restore(Some(_))) }

    pub(crate) const fn is_recovery(self) -> bool { matches!(self, Self { extent: Extent::Workloads(_), purpose: Purpose::Restore(_), .. }) }

    pub(crate) const fn is_drift(self) -> bool { matches!(self.purpose, Purpose::Drift) }
}

#[derive(Clone, Copy, strum::EnumTryAs)]
pub(crate) enum Extent<'plan> {
    Apps(&'plan Apps),
    Machine(Cut<'plan>),
    Workloads(&'plan BTreeSet<Address>),
}

#[derive(Clone, Copy)]
pub(crate) enum Purpose<'plan> {
    Release,
    Save,
    Deliver(Option<&'plan SecretString>),
    Execute(&'plan Executable),
    Drift,
    Restore(Option<Revision>),
    Rotate(Option<&'plan Snapshot>),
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

    pub(crate) fn copied(self, archive: Uuid, captured: Timestamp) -> CopiedResource {
        CopiedResource { source: CopySource::Environment { name: self.environment.clone().into(), archive }, captured, cleared: None }
    }
}

// --- [PROPOSALS]

pub struct Proposal<'project> {
    pub plan: Plan,
    pub executable: Option<Box<Executable>> = None,
    pub(crate) state: Planned<'project>,
    pub(crate) terms: Terms = Terms { .. },
}

impl fmt::Debug for Proposal<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Proposal").field("plan", &self.plan).finish_non_exhaustive() }
}

impl Proposal<'_> {
    pub(crate) fn approval(&self, source: &impl Serialize) -> Result<Option<Fingerprint>, DeploymentError> {
        let Plan { basis, selection, schemas, applications, inputs, instances, awaiting_restore, .. } = &self.plan;
        let reviewed = basis.zip(self.executable.as_deref());
        reviewed.map(|(state, executable)| executable.approval(&(source, state, selection, schemas, applications, inputs, instances, awaiting_restore))).transpose()
    }
}

pub(crate) enum Planned<'project> {
    Blocked,
    Opening(Box<Opening<'project>>),
    Ready(Box<Deployment<'project>>),
}

pub(crate) struct Opening<'project> {
    pub planner: Planner<'project>,
    pub state: Snapshot,
}

pub(crate) struct Deployment<'project> {
    pub assignment: Assignment<'project>,
    pub graph: Graph<Infrastructure>,
    pub artifacts: Artifacts<'project>,
    pub reviewed: Option<Revision>,
    pub basis: Basis,
    pub key: SecretString,
    pub refusals: Refusals,
}

pub(crate) struct Artifacts<'project> {
    pub recovered: Option<Box<Snapshot>> = None,
    pub builds: Builds<'project>,
    pub images: HashMap<Reference, PinnedImage>,
    pub schemas: SchemaInputs,
    pub endpoints: BTreeMap<Address, EndpointPlan> = BTreeMap::new(),
    pub archiving: BTreeMap<Name, Archiving> = BTreeMap::new(),
}

// --- [PLANNER]

#[derive(derive_more::Deref)]
pub(crate) struct Planner<'project> {
    #[deref]
    pub operator: Operator<'project>,
    pub intended: &'project Intended<'project>,
    pub review: Review<'project>,
    pub apps: Apps,
    pub grants: Grants,
    pub left_alone: BTreeSet<Address>,
}

impl<'project> Planner<'project> {
    fn new(operator: Operator<'project>, intended: &'project Intended<'project>, review: Review<'project>) -> Self {
        let apps = match review.extent {
            Extent::Apps(apps) => apps.clone(),
            Extent::Machine(_) => Apps::new(),
            Extent::Workloads(owners) => owners.iter().filter_map(|owner| Id::try_from(owner).ok()).collect(),
        };
        Self { operator, intended, review, apps, grants: Grants::default(), left_alone: BTreeSet::new() }
    }

    pub(crate) const fn is_whole(&self) -> bool { self.apps.is_empty() && self.review.restates() }

    // --- [VERSIONS]

    pub(crate) fn returned(&self, app: &Name) -> Option<&'project Release> {
        let goes_back = self.intended.restores() && self.review.restates() && !self.review.restores();
        let is_chosen = self.apps.is_empty() || self.apps.iter().any(|chosen| chosen.name() == app);
        self.intended.releases.get(app).filter(|_| goes_back && is_chosen)
    }

    fn returning(&self, database: &Address) -> Option<String> { self.returned(database.root().try_as_app_ref()?)?.contents.schema(database).map(str::to_owned) }

    fn is_recorded(&self, owner: &Address) -> bool { self.intended.restores() || self.intended.release_of(owner).is_some() }

    pub(crate) fn released_image(&self, owner: &Address, image: &Reference) -> Option<PinnedImage> {
        let released = || self.intended.release_of(owner)?.running.images.values().next().cloned();
        let digest = self.review.is_repair().then(|| released().or_else(|| image.digest()?.parse().ok())).flatten()?;
        Some(PinnedImage::new(image, digest))
    }

    pub(crate) fn resumes(&self, waiting: &WaitingVersion) -> bool {
        let identity = waiting.request.work_of::<Contents>().and_then(|contents| Some(self.intended.releases.get(contents.app.id.name())?.contents.identity == contents.identity));
        identity.unwrap_or_default()
    }

    fn origin(&self, app: &App) -> Origin<'project> {
        let app = app.id.name();
        let released = self.intended.releases.get(app).map(Origin::Release).or_else(|| self.intended.promoted.get(app).map(Origin::Promoted));
        let reviewed = || self.review.saved().map(|saved| saved.inputs_of(app).map_or(Origin::Unreviewed, Origin::Reviewed));
        released.or_else(reviewed).unwrap_or(Origin::Source)
    }

    // --- [SELECTION]

    pub(crate) fn selecting(&self) -> Change {
        let chosen = match self.review.extent {
            Extent::Apps(_) => self.apps.iter().map(Address::from).collect(),
            Extent::Machine(cut) => cut.workloads.clone(),
            Extent::Workloads(owners) => owners.iter().filter(|owner| matches!(owner.kind(), Kind::App | Kind::Container | Kind::Daemon)).cloned().collect(),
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
        self.document.apps.iter().filter(move |app| placed.contains(&app.id) && self.includes(placement, &Address::from(&app.id)))
    }

    pub(crate) fn fetched(&self, placement: &Placement) -> impl Iterator<Item = &'project App> {
        let apps = self.review.machine().into_iter().flat_map(|cut| placement.runs_on(cut.machine)).map(|(run, _)| &run.process.app).collect::<BTreeSet<_>>();
        self.document.apps.iter().filter(move |app| apps.contains(&app.id))
    }

    fn include_dependencies(&mut self, placement: &Placement) -> Result<(), DeploymentError> {
        if self.apps.is_empty() || self.review.workloads().is_some() {
            return Ok(());
        }
        let additional = self.deployed(placement).map(|app| &app.id).filter(|id| !self.apps.contains(*id)).collect::<Vec<_>>();
        match additional.first().copied() {
            Some(app) if self.review.saved().is_some() => Err(DeploymentError::Stale { environment: self.name().clone(), reason: format!("{app} now needs to be deployed") }),
            Some(app) if self.intended.restores() => Err(Site::from(app).refuse("must be running before a rollback of its caller can leave it unchanged").into()),
            Some(app) if !self.intended.promoted.is_empty() => Err(DeploymentError::from(RedeploymentError::Unstarted).at(app)),
            Some(_) | None => {
                self.apps.extend(additional.into_iter().cloned());
                Ok(())
            }
        }
    }

    // --- [STATE]

    async fn recorded(&self) -> Result<Result<Snapshot, DeploymentError>, DeploymentError> {
        let stored = if let Purpose::Rotate(Some(expected)) = self.review.purpose { Ok(expected.clone()) } else { self.state().await };
        if let (Ok(state), Some(saved)) = (&stored, self.review.saved()) {
            saved.admit(self, state).await?;
        }
        Ok(stored)
    }

    fn intent(&self, state: Option<&Snapshot>) -> Result<Intent, DeploymentError> {
        let intent = placement(self.document, self.environment, &state.map_or_default(Snapshot::native))?;
        state.map_or(Ok(()), |state| self.require_archives(state, &intent.resources.instances))?;
        Ok(intent)
    }

    // --- [ARTIFACTS]

    fn releasing(&self, placement: &Placement, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> impl Iterator<Item = &'project App> {
        self.deployed(placement).chain(self.fetched(placement)).filter(move |app| !waiting.contains_key(&Address::from(&app.id)))
    }

    pub(crate) fn unbuildable(&self, placement: &Placement) -> BTreeMap<Address, BTreeMap<RecordedAddress, Absence>> {
        let missing = self.grants.missing(placement);
        let built = self.document.apps.iter().filter(|app| !self.intended.releases.contains_key(app.id.name()));
        let unbuildable = built.filter_map(|app| {
            let address = Address::from(&app.id);
            let absent = missing.get(&address)?;
            let programs = self.document.built_apps(app).into_iter().flat_map(|app| self.values().build(app));
            let suppliers = programs.flat_map(|program| program.fields().map(|field| field.supplier).collect::<Vec<_>>());
            let read = suppliers.filter_map(|supplier| if let Supplier::Granted(contract) = supplier { Some(contract) } else { None }).collect::<BTreeSet<_>>();
            let needed = absent.iter().filter(|(contract, _)| read.contains(contract)).map(|(contract, absence)| (contract.clone(), absence.clone())).collect::<BTreeMap<_, _>>();
            (!needed.is_empty()).then(|| (address.child(Segment::Artifacts), needed))
        });
        unbuildable.collect()
    }

    fn contents(&self, placement: &Placement, artifacts: &Artifacts<'_>, state: &Snapshot, key: &SecretString) -> Result<BTreeMap<Name, Contents>, DeploymentError> {
        let digests = artifacts.schemas.digests().collect::<Vec<_>>();
        let waiting = writers::waiting(state, &placement.dependencies);
        let contents = self.releasing(placement, &waiting).map(|app| {
            let receipts = self.grants.receipts(&(&app.id).into());
            let contents = match self.intended.releases.get(app.id.name()) {
                Some(release) => release.contents.supplied(state.app_generations(self.values(), app, &placement.resources.instances), receipts),
                None => Contents::new(app, self.environment, placement, &digests, artifacts.builds.identities(app.id.name())?, (self.values(), receipts), (state, key))?,
            };
            Ok((app.id.name().clone(), contents))
        });
        contents.collect()
    }
}

// --- [DESIRED_STATE]

#[derive(derive_more::Deref)]
pub(crate) struct Desired<'project> {
    #[deref]
    pub planner: Planner<'project>,
    pub intent: Intent,
    pub selection: Selection,
    pub missing: Vec<Missing>,
}

impl<'project> Desired<'project> {
    pub(crate) fn concerns(&self, subject: &Subject) -> bool { self.is_about(&self.selection, &self.intent.routes, |_| true, subject) }

    pub(crate) fn images(&self) -> impl Iterator<Item = (Address, &Reference)> {
        let runs = self.intent.processes.iter().filter_map(|run| match &self.document.apps.find(run.process.app.name())?.source {
            Source::Image(image) => Some((run.address(), &image.reference.reference)),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => None,
        });
        runs.chain(self.intent.resources.containers.iter().map(|container| (Address::from(&container.id), container.image.as_ref())))
    }

    fn unavailable(&self) -> Vec<Refusal> {
        let (values, instances) = (self.values(), &self.intent.resources.instances);
        let hosted = instances.iter().filter(|instance| instance.hosting.provider().is_some()).map(Instance::address).collect();
        let declared = self.declarations().into_iter().filter_map(|declaration| {
            let refused = unavailable(&declaration, &hosted)?;
            Some(if declaration.address.kind() == Kind::Container { Refusal { at: declaration.address.into(), ..refused } } else { refused })
        });
        let unstated = self.environment.machines.iter().filter(|machine| machine.reach() == Reach::Priced);
        let unstated = unstated.map(|machine| Site::from(&machine.id).refuse("states neither the image a new server launches from nor the ID of an existing one"));
        let builds = self.view.apps().filter(|app| !self.intended.releases.contains_key(app.id.name())).flat_map(|app| values.build(app));
        let programs = values.programs().chain(builds).flat_map(|program| program.unavailable()).unique();
        let [system, user] = [EngineHome::System, EngineHome::User(Path::new("~"))].map(|home| trust(home, &self.project));
        let folders = [CONTAINER_AUTHORITIES, &system, &user];
        let supplied = instances.iter().flat_map(|instance| {
            let file = |folder: &str| if instance.hosting.provider().is_some() { authority(folder, instance.name()) } else { shared_authority(folder) };
            folders.map(|folder| (file(folder), instance.address()))
        });
        let readers = values.programs().collect_vec();
        let stated = readers.iter().flat_map(Program::authorities).filter_map(|authority| Some((authority, authority.app.address(authority.key)?)));
        let stated = stated.flat_map(|(authority, request)| folders.map(|folder| (authority_path(folder, authority.app, authority.key), request.clone())));
        let trusted = supplied.chain(stated).collect::<BTreeMap<_, _>>();
        let displacing = self.view.running().flat_map(|program| program.inputs).filter_map(|Input { at, destination, .. }| {
            let Destination::File(path, _) = destination else { return None };
            let server = trusted.get(path)?;
            Some(at.refuse(format!("programs that connect to `{server}` find its certificate authority at this path. Choose another one")))
        });
        unstated.chain(instances.iter().filter_map(hosted::unsupported)).chain(declared).chain(programs).chain(displacing).collect()
    }

    async fn schemas(&self, state: Option<&Snapshot>) -> (SchemaInputs, Vec<(Address, DeploymentError)>) {
        let declared = || DeclaredSchema::served(&self.intent.resources.instances).chain(ExternalRequest::declared(self.view).filter_map(|bound| bound.schema()));
        let included = || declared().filter(|schema| self.concerns(&schema.owner.clone().into()));
        let applied = state.map_or_default(|state| SchemaInputs::applied(included().filter(|schema| self.is_recorded(&schema.owner)), state, |database| self.returning(database)));
        let read = async |folder: &Path| match self.review.saved().and_then(|saved| saved.files(folder)) {
            Some(files) => Ok(files),
            None => self.host.read_sql(folder).await,
        };
        let captured = included().filter(|schema| state.is_none() || !self.is_recorded(&schema.owner));
        let (captured, unread) = SchemaInputs::capture(read, captured, self.run.parallel).await;
        (captured.beside(applied), unread)
    }

    async fn draft(self, stored: Result<Snapshot, DeploymentError>) -> Result<Draft<'project>, DeploymentError> {
        let mut findings = Findings::default();
        let (state, registry) = (findings.settle(&self.environment.id, stored), self.registry()?);
        let users = self.images().filter(|(owner, _)| self.concerns(&owner.clone().into()));
        let (released, users): (Vec<_>, Vec<_>) = users.partition_map(|(owner, image)| match self.released_image(&owner, image) {
            Some(released) => Either::Left((owner, image, released)),
            None => Either::Right((owner, image)),
        });
        let resolving = join_all(users.iter().map(|(_, image)| *image).unique().map(async |image| (image, registry.resolve(image).await)));
        let ((mut inventory, machines, mut majors), resolved, (schemas, unread_schemas)) = tokio::join!(Box::pin(self.survey(state.as_ref())), resolving, self.schemas(state.as_ref()));
        let ((platforms, images), unresolved): ((Vec<_>, Vec<_>), HashMap<_, _>) = resolved.into_iter().partition_map(|(reference, answer)| match answer {
            Ok(image) => Either::Left(((reference.whole(), image.architectures()), (reference.clone(), image.image))),
            Err(error) => Either::Right((reference, Report::new(error).to_string())),
        });
        let unresolved = users.iter().filter_map(|(owner, image)| Some((owner.root(), unresolved.get(image)?))).unique_by(|(owner, _)| *owner);
        let unresolved = unresolved.map(|(owner, reason)| unread(owner.clone(), reason.as_str()));
        findings.extend(unread_schemas.into_iter().map(|(share, error)| error.at(share)).chain(unresolved).chain(self.unavailable().into_iter().map(DeploymentError::from)));
        findings.extend(self.grants.failure().filter(|_| state.is_some()).map(|failure| Note::UnreadGrants { reason: Report::new(failure).to_string() }));
        inventory.record(findings);

        let is_answering = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|on| inventory.machines.get(on.name()).is_some_and(|machine| machine.host.is_some()));
        let stays = |owner: &Address| self.intended.release_of(owner).is_none_or(|release| release.running.images.keys().all(is_answering));
        let moving = released.iter().filter(|(owner, ..)| !stays(owner)).unique_by(|(_, image, _)| *image).map(async |(_, image, released)| {
            let offered = registry.resolve(&released.reference).await;
            let offered = offered.inspect_err(|error| tracing::warn!(%image, error = %Report::new(error), "could not read which machines a released image runs on"));
            Some((image.whole(), offered.ok()?.architectures()))
        });
        inventory.platforms = join_all(moving).await.into_iter().flatten().chain(platforms).collect();
        let images = released.into_iter().map(|(_, image, released)| (image.clone(), released)).chain(images).collect();
        let builds = Builds { builders: Builders::new(self.operator.clone()), registry, sources: None, artifacts: BTreeMap::new() };
        let mut draft = Draft { desired: self, state, machines, inventory, artifacts: Artifacts { builds, images, schemas, .. }, placement: None, differences: Vec::new(), external: Vec::new() };
        draft.recover().await?;
        for instance in &mut draft.desired.intent.resources.instances {
            let latest = majors.remove(instance.name());
            if let (Hosting::Provider { major, .. }, Some(latest)) = (&mut instance.hosting, latest) {
                *major = latest;
            }
        }
        Ok(draft)
    }
}

// --- [DRAFTS]

#[derive(derive_more::Deref)]
pub(crate) struct Draft<'project> {
    #[deref]
    desired: Desired<'project>,
    state: Option<Snapshot>,
    machines: BTreeMap<Name, Reached>,
    inventory: Inventory,
    artifacts: Artifacts<'project>,
    placement: Option<Placement>,
    differences: Vec<Result<Option<Difference>, DeploymentError>>,
    external: Vec<desired::Desired<Infrastructure>>,
}

impl<'project> Draft<'project> {
    fn known(&self) -> Option<&Snapshot> { self.artifacts.recovered.as_deref().or(self.state.as_ref()) }

    fn baseline(&self) -> Option<&Snapshot> { self.state.as_ref().filter(|_| !self.review.restores()) }

    fn connectivity(&self) -> Option<Connectivity<'_>> { self.connectivity_of(self.placement.as_ref()?) }

    fn connectivity_of<'plan>(&'plan self, placement: &'plan Placement) -> Option<Connectivity<'plan>> { Some(self.operator.connectivity(placement, self.known()?, (&self.inventory).into())) }

    fn addresses(&self) -> MachineAddresses<'_> { MachineAddresses { environment: self.environment, grants: &self.grants, inventory: &self.inventory, machines: &self.machines } }

    fn covers(&self, subject: &Subject) -> bool { self.placement.as_ref().map_or_else(|| self.concerns(subject), |placement| self.reaches(placement, subject)) }

    // --- [STATE]

    async fn recover(&mut self) -> Result<(), DeploymentError> {
        if let Some(state) = &self.state {
            self.artifacts.recovered = boxed(|| self.recover_records(state, &self.machines)).await?;
        }
        if let Some(recovered) = &self.artifacts.recovered {
            self.desired.intent = self.desired.planner.intent(Some(recovered))?;
            self.artifacts.schemas.relocate(&self.desired.intent.resources.instances);
        }
        if let Some(saved) = self.review.saved() {
            saved.bind_schemas(None, &mut self.artifacts.schemas)?;
        }
        let environment = self.environment;
        let (checked, archiving, unattended) = tokio::join!(self.require_archive_store(), self.admitted_servers(&self.intent.resources.instances), boxed(|| self.unattended()));
        let mut findings = unattended?;
        findings.extend(checked.err().into_iter().chain(monitoring::requirements(environment, &self.secrets)).map(|error| error.at(&environment.id)));
        self.artifacts.archiving = findings.settle(&environment.id, archiving).unwrap_or_default();
        self.inventory.record(findings);
        Ok(())
    }

    async fn unattended(&self) -> Result<Findings, DeploymentError> {
        let Some(state) = &self.state else { return Ok(Findings::default()) };
        let (environment, Resources { daemons, containers, instances, .. }) = (self.environment, &self.intent.resources);
        let concerns = |owner: Address| self.concerns(&Subject::Declared(owner));
        let has_workloads = self.intent.processes.iter().any(|process| process.trigger.is_deferred() && concerns((&process.process).into()))
            || daemons.iter().any(|daemon| daemon.schedule.is_some() && concerns((&daemon.id).into()))
            || containers.iter().any(|container| container.run == zirbana::container::Run::Manual && concerns((&container.id).into()));
        let has_alerts = monitoring::enabled(environment)
            && (environment.backup.as_ref().is_some_and(|backup| backup.schedule.is_some())
                || environment.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some())
                || instances.iter().flat_map(|instance| &instance.shares).any(|share| share.kind.messages().next().is_some()));
        let is_watched = |stated: &Override| stated.rollout.as_ref().is_some_and(|strategy| strategy.bake.is_some());
        let is_ranged = |rule: &&Place| matches!(rule.replicas, Replicas::Autoscale(_));
        let fails_over = |standbys: Standbys| standbys.failover() != Failover::Manual;
        let declared = [
            (Unattended::Workloads, has_workloads),
            (Unattended::Rollouts, environment.overrides.iter().any(|stated| is_watched(stated) && concerns((&stated.app).into()))),
            (Unattended::Autoscaling, environment.place.iter().filter(is_ranged).filter_map(|rule| rule.workload.declared()).any(|workload| concerns(workload.clone()))),
            (Unattended::Pools, self.is_whole() && !environment.machine_pools.is_empty()),
            (Unattended::Recovery, self.is_whole() && !environment.machines.is_empty() && environment.recovery.automatic().is_some()),
            (Unattended::Failover, environment.instances.iter().any(|instance| instance.standbys.is_some_and(fails_over) && concerns((&instance.id).into()))),
            (Unattended::Alerts, has_alerts),
        ];
        let work = declared.into_iter().filter(|(_, is_declared)| *is_declared).map(|(work, _)| work).collect::<BTreeSet<_>>();
        let certificates = self.renewal_windows(state, &self.intent.routes);
        let asking = (self.document.state.is_some() && !(work.is_empty() && certificates.is_empty())).then(async || Ok::<_, DeploymentError>(installed(&self.partition().await?).await?));
        let is_attended = OptionFuture::from(asking).await.transpose()?.unwrap_or_default();
        let renewals = (!certificates.is_empty()).then_some(Note::CertificateRenewals { certificates, is_attended });
        Ok((!is_attended && !work.is_empty()).then_some(Note::WithoutController { work }).into_iter().chain(renewals).collect())
    }

    // --- [PLACEMENT]

    async fn place(&mut self) -> Result<(), DeploymentError> {
        let (assigned, findings) = boxed(|| self.assign()).await;
        self.inventory.record(findings);
        let placement = match assigned {
            Ok(placement) => self.run.bounded(async || self.relaying(placement).await).await?,
            Err(conflict) => {
                self.inventory.unscheduled = Some(conflict);
                return Ok(());
            }
        };
        boxed(|| self.review_placement(&placement)).await;
        let sanitizing = self.require_sanitizing(&placement.resources.instances).await;
        self.inventory.unscheduled = schedule::isolation(self.environment, &placement).and(sanitizing).err();
        let unsaved = self.unsaved_images(&placement).collect::<Findings>();
        self.inventory.record(unsaved);
        boxed(|| self.lend(&placement)).await?;
        self.placement = Some(placement);
        Ok(())
    }

    async fn relaying(&self, mut placement: Placement) -> Result<Placement, DeploymentError> {
        if self.document.state.is_some() && placement.relays.values().any(BTreeSet::is_empty) {
            let fleet = Fleet::open(self.partition().await?).await?;
            let enrollment = fleet.read().await?;
            let controllers = fleet.members(&enrollment).map(|(machine, _)| machine).filter(|machine| self.find::<Machine>(*machine).is_some()).cloned().collect::<BTreeSet<_>>();
            placement.relays.values_mut().filter(|on| on.is_empty()).for_each(|on| on.clone_from(&controllers));
        }
        Ok(placement)
    }

    fn unsaved_images(&self, placement: &Placement) -> impl Iterator<Item = Note> {
        let built = self.deployed(placement).filter(|app| self.repository().is_none() && !matches!(app.source, Source::Image(_)));
        let alone = built.filter_map(|app| {
            let address = Address::from(&app.id);
            Some((placement.on(&address).machines().exactly_one().ok()?.clone(), [address]))
        });
        grouped::<_, _, BTreeSet<_>>(alone).into_iter().map(|(machine, apps)| Note::UnsavedImages { machine: Address::from(&machine), apps })
    }

    async fn lend(&mut self, placement: &Placement) -> Result<(), DeploymentError> {
        let Some(connectivity) = self.connectivity_of(placement) else { return Ok(()) };
        let grants = self.grants.clone().located(&connectivity);
        let declaration = grants.declaration(&connectivity, Scope::everything());
        let lent = grants.observed(connectivity.state, &declaration).await?.grants;
        let mut findings = Findings::default();
        if self.review.restates() && !self.review.is_drift() {
            findings.extend(declaration.stranded(&lent).into_iter().map(|(object, users)| {
                refused(&object, format!("is in use by {}, and no public route leads to it in this definition. Keep its route until they let go", users.iter().format(" and ")))
            }));
            let ended = yielding_borrowers(&lent).into_iter().filter(|(object, _)| !placement.dependencies.declares(object));
            findings.extend(ended.map(|(object, users)| Note::YieldingUse { object, users }));
            findings.extend(pool_users(&lent).into_iter().map(|(database, consumers)| Note::SharedPooler { database, consumers }));
            findings.extend(consumers(&lent, |_, lease| lease.permit == Permit::Revoked).into_iter().map(|(object, consumers)| Note::RevokedGrant { object, consumers }));
        }
        self.inventory.record(findings);
        self.desired.planner.grants = grants;
        self.artifacts.recovered.as_deref_mut().into_iter().chain(&mut self.state).for_each(|state| state.grants.clone_from(&lent));
        Ok(())
    }

    // --- [OBSERVATION]

    async fn observe(&mut self) {
        let connectivity = self.connectivity();
        let mut findings = self.baseline().map_or_default(|state| self.host_settings(connectivity.as_ref(), state));
        findings.extend(self.standing_notes());
        let programs = OptionFuture::from(connectivity.as_ref().map(|connectivity| boxed(|| self.programs(connectivity))));
        let suppliers = OptionFuture::from(connectivity.as_ref().map(|connectivity| boxed(|| self.hosted_servers(connectivity))));
        let comparing = OptionFuture::from(self.baseline().map(|state| boxed(|| self.compare(state))));
        let admits_operator = self.known().is_some_and(|known| messaging(&known.services).any(|database| known.is_hosted(&database.instance)));
        let (programs, hosted, differences) = if admits_operator {
            let (hosted, differences) = tokio::join!(suppliers, comparing);
            (programs.await, hosted, differences)
        } else {
            tokio::join!(programs, suppliers, comparing)
        };
        let (exchange, services, (units, leaving), served) = programs.unwrap_or_default();
        let (managed, hosted) = hosted.unwrap_or_default();
        findings.extend([served, hosted, self.known().map_or_default(|known| self.queues(&exchange, known))]);
        drop(connectivity);

        self.inventory.record(findings);
        for (on, instance, service) in services {
            self.inventory.machines.entry(on).or_default().services.insert(instance, service);
        }
        (self.inventory.managed, self.inventory.units, self.inventory.leaving, self.inventory.exchange) = (managed, units, leaving, Arc::new(exchange));
        self.differences = differences.unwrap_or_default();
        let (copies, empty) = boxed(|| self.starting_copies()).await;
        let workloads = self.workloads();
        self.inventory.record(empty);
        self.inventory.record(workloads);
        self.inventory.copies = copies;
        (self.inventory.renamed, self.inventory.undeclared) = self.known().map_or_default(|known| (known.moving.clone(), self.undeclared(known)));
    }

    async fn programs(
        &self,
        connectivity: &Connectivity<'_>,
    ) -> (MessageExchange, Vec<(Name, Name, rollout::Service)>, (BTreeMap<Name, zirbana_service_manager::Observation>, BTreeMap<Address, Name>), Findings) {
        let exchange = boxed(|| self.exchange(connectivity)).await;
        let serving = (!self.review.is_recovery()).then(|| boxed(|| self.servers(connectivity, &exchange)));
        let shared = self.baseline().map(|_| boxed(|| filesystems::observe(connectivity, &self.machines, self.run.parallel)));
        let (served, shared, (supervised, units, leaving)) = tokio::join!(OptionFuture::from(serving), OptionFuture::from(shared), boxed(|| self.supervision(connectivity, &exchange)));
        let ((served, services), relays) = (served.unwrap_or_default(), self.environment.machines.iter().map(|machine| RelayHost { exchange: &exchange, connectivity, machine: &machine.id }));
        let undelivered = relays.flat_map(|relay| relay.undelivered()).collect::<Findings>();
        let findings = [Findings::read(shared.into_iter().flatten()), served, supervised, undelivered].into_iter().collect();
        (exchange, services, (units, leaving), findings)
    }

    fn queues(&self, exchange: &MessageExchange, state: &Snapshot) -> Findings {
        let (observations, failures) = exchange.observations(state);
        let failures = failures.into_iter().filter(|(queue, _)| self.concerns(&queue.clone().into())).map(|(queue, failure)| failure.at(queue));
        let mut findings = observations.into_iter().collect::<Findings>();
        findings.extend(failures);
        findings
    }

    async fn starting_copies(&self) -> (BTreeMap<Address, CopiedResource>, Findings) {
        let mut findings = Findings::default();
        let Some((original, state)) = self.review.original.zip(self.known()).filter(|(_, state)| !Original::is_filled(state)) else { return (BTreeMap::new(), findings) };
        let (branched, loaded) = self.intent.resources.instances.iter().partition::<Vec<_>, _>(|instance| instance.hosting.provider().is_some());
        let owners = loaded.into_iter().flat_map(|instance| &instance.shares).filter(|share| !share.is_read()).map(|share| &share.owner);
        let owners = owners.filter(|owner| matches!(owner.kind(), Kind::Database | Kind::Kv | Kind::Bucket)).cloned().collect::<BTreeSet<_>>();
        let requests = original.document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
        let copied = requests.filter(|(.., request)| request.is_copied()).map(|(app, key, request)| request.address(&app.id, key)).collect::<BTreeSet<_>>();
        let archived = if branched.is_empty() { owners.clone() } else { &owners & &copied };
        let archives = async {
            let archives = Context::new(self.run, self.host, original.document).operator(original.environment)?.latest_sanitized(&archived).await?;
            Ok::<_, DeploymentError>(archives.into_iter().map(|(owner, Archive { id, captured, .. })| (owner, original.copied(id, captured))).collect::<BTreeMap<_, _>>())
        };
        let archives = OptionFuture::from((!archived.is_empty()).then(|| Box::pin(archives))).await.unwrap_or_else(|| Ok(BTreeMap::new()));
        let servers = branched.iter().filter_map(|instance| Some((*instance, &self.inventory.managed.get(instance.name())?.configuration)));
        let branches = servers.clone().filter_map(|(_, server)| server.branch.as_ref()).flat_map(ServerBranch::copies).map(|(owner, copied)| (owner.clone(), copied)).collect::<BTreeMap<_, _>>();
        let databases = servers.flat_map(|(instance, _)| &instance.shares).map(|share| &share.owner).filter(|owner| owner.kind() == Kind::Database && state.work(owner).is_none());
        let (databases, is_branching) = (databases.cloned().collect_vec(), !branched.is_empty());
        let Some(archives) = findings.settle(Segment::Backup, archives) else { return (BTreeMap::new(), findings) };
        let starting = owners.into_iter().filter(|_| is_branching || !archives.is_empty()).chain(databases).collect_vec();
        let copies = archives.into_iter().chain(branches).collect::<BTreeMap<_, _>>();
        findings.extend(starting.into_iter().filter(|owner| !copies.contains_key(owner)).map(|owner| Note::WithoutData { owner, environment: original.environment.clone() }));
        (copies, findings)
    }

    fn standing_notes(&self) -> impl Iterator<Item = Note> {
        let known = self.known();
        let shared = known.into_iter().flat_map(|known| {
            known.services.instances.keys().filter_map(|server| {
                let environments = known.leases_on(server).map(|(consumer, _)| consumer.clone()).collect::<BTreeSet<_>>();
                (!environments.is_empty()).then(|| Note::SharedServer { server: known.services.address(server), environments })
            })
        });
        let left = self.state.as_ref().and_then(|state| state.leaving(self.environment));
        let left = left.map(|policy| Note::LeftStore { store: policy.store.to_string(), prefix: self.archive_prefix() });
        let delegated = self.delegated_names(&self.intent.routes).into_iter().filter(move |(hostname, _)| known.is_none_or(|known| known.certified(hostname).is_none()));
        shared.chain(left).chain(delegated.map(|(hostname, records)| Note::DelegatedName { hostname: hostname.clone(), records }))
    }

    async fn exchange(&self, Connectivity { placement, state, .. }: &Connectivity<'_>) -> MessageExchange {
        let is_running = |server: &Name| {
            let unit = self.project.container_name(server);
            let engine = state.writer(server).ok().and_then(|server| self.machines.get(server.machine?.name())?.engine.as_ref());
            state.is_hosted(server) || engine.is_some_and(|engine| engine.observed.running(&unit).is_some())
        };
        let read = boxed(|| MessageExchange::read(self, &placement.resources.instances, (*state).into(), is_running)).await;
        boxed(|| read.placed(placement).reviewed(self, (*state).into())).await
    }

    fn workloads(&self) -> Findings {
        let Some(state) = &self.state else { return Findings::default() };
        let (placement, clusters) = (self.placement.as_ref(), &self.inventory.contents);
        let workloads = Workloads { operator: self, intent: &self.intent, placement, machines: &self.machines, clusters, state };
        workloads.observations(|machine| self.inventory.is_silent(machine)).into_iter().collect()
    }

    // --- [ARTIFACTS]

    async fn build(&mut self) -> Result<(), DeploymentError> {
        let is_open = self.inventory.excluded_operators().next().is_none() && !self.inventory.is_blocked() && !self.review.is_drift();
        if let Some(placement) = self.placement.as_ref().filter(|_| is_open) {
            self.desired.planner.include_dependencies(placement)?;
            let failed = boxed(|| self.build_apps()).await;
            self.inventory.record(failed);
        }
        let changed = changed_schemas(&self.intended.promoted, self.artifacts.schemas.digests()).collect::<Findings>();
        self.inventory.record(changed);
        let (changes, findings) = boxed(|| self.endpoints()).await;
        self.inventory.record(findings);
        let (external, endpoints): (Vec<_>, Vec<_>) = changes.into_iter().unzip();
        (self.external, self.artifacts.endpoints) = (external.into_iter().flatten().collect(), endpoints.into_iter().flatten().collect());
        Ok(())
    }

    async fn build_apps(&mut self) -> Findings {
        let Self { desired, state, machines, inventory, artifacts: Artifacts { builds, .. }, placement: Some(placement), .. } = self else { return Findings::default() };
        let (desired, state, machines, inventory, placement) = (&*desired, state.as_ref(), &*machines, &*inventory, &*placement);
        let engine = |machine: &Name| machines.get(machine)?.engine.as_ref().map(|engine| (&engine.docker.docker, &engine.daemon.platform));
        let engines = Engines::new(&desired.environment.machines, engine, |machine| inventory.platform(machine));
        let (waiting, unbuildable) = (state.map_or_default(|state| writers::waiting(state, &placement.dependencies)), desired.unbuildable(placement));
        let is_built = |app: &App| !matches!(app.source, Source::Image(_)) && !unbuildable.contains_key(&Address::from(&app.id).child(Segment::Artifacts));
        let requests = desired.releasing(placement, &waiting).filter(|app| is_built(app)).unique_by(|app| &app.id).map(|app| {
            let machines = placement.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.machines()).map(Id::name).unique();
            ImageRequest::new(app, desired.origin(app), machines.collect(), &engines)
        });
        let suppliers = |_: &App| MachineAddresses { environment: desired.environment, grants: &desired.grants, inventory, machines };
        let saves = matches!(desired.review.purpose, Purpose::Save);
        Box::pin(builds.settle(&requests.collect_vec(), state, suppliers, &engines, saves)).await.into_iter().collect()
    }

    async fn endpoints(&self) -> (Vec<(Option<desired::Desired<Infrastructure>>, Option<(Address, EndpointPlan)>)>, Findings) {
        let (addresses, schemas) = (self.addresses(), &self.artifacts.schemas);
        let requests = ExternalRequest::declared(self.view).collect_vec();
        let included = requests.iter().filter(|bound| self.concerns(&Address::from(bound.address.root().clone()).into()));
        let compared = join_all(included.map(async |bound| {
            let comparing = async {
                let Some(state) = self.state.as_ref().filter(|_| bound.reconciled().is_some() && !schemas.is_unread(&bound.address)) else { return Ok(None) };
                if self.is_recorded(&bound.address) {
                    let returning = self.returning(&bound.address).map(async |version| bound.resolve(self, &addresses)?.require_version(&version).await);
                    return OptionFuture::from(returning).await.transpose().map(|_| None);
                }
                let docker = self.local_docker().await?;
                Box::pin(bound.resolve(self, &addresses)?.compare(&docker, schemas, state)).await.map(Some)
            };
            (bound, comparing.await)
        }));
        let mut findings = Findings::default();
        let changes = compared.await.into_iter().map(|(bound, compared): (_, Result<_, DeploymentError>)| {
            let (plan, observation) = findings.settle(bound.address.clone(), compared).flatten().unzip();
            findings.extend(observation.map(|observation| (bound.address.clone(), observation)));
            let is_known = self.state.as_ref().is_some_and(|state| matches!(state.work(&bound.address), Some(Work::Endpoint(_))));
            let change = bound.change(bound.resolve(self, &addresses).and_then(|endpoint| endpoint.describe()).ok().as_ref(), schemas);
            let change = if is_known || bound.reconciled().is_some() { desired::Desired::recorded(change.address, change.work).needing(change.needs) } else { change };
            ((!self.is_recorded(&bound.address)).then_some(change), plan.map(|plan| (bound.address.clone(), plan)))
        });
        let changes = changes.collect::<Vec<_>>();
        let tasks = requests.iter().flat_map(|bound| {
            let endpoint = &bound.address;
            bound.refused_tasks().map(move |(task, _)| match bound.reconciled() {
                Some(_) => Note::LeftOutSeed { task, endpoint: endpoint.clone() },
                None => Note::ReadOnlyTask { task, endpoint: endpoint.clone() },
            })
        });
        let partitioned = requests.iter().filter_map(|bound| {
            let partitions = bound.reconciled()?.structure.as_ref()?.partitioned();
            (!partitions.is_empty()).then(|| Note::PartitionsByApply { endpoint: bound.address.clone(), tables: partitions.keys().map(ToString::to_string).collect() })
        });
        let unapplied = grouped::<_, _, BTreeSet<_>>(self.view.unapplied().map(|(database, field)| (database, [field.to_owned()])));
        findings.extend(tasks.chain(partitioned).chain(unapplied.into_iter().map(|(database, fields)| Note::KeptSchema { database, fields })));
        (changes, findings)
    }

    // --- [PROPOSAL]

    async fn propose(mut self) -> Result<Proposal<'project>, DeploymentError> {
        let basis = self.state.as_ref().map(Snapshot::fingerprint).and_then(|basis| self.inventory.settle(&self.desired.environment.id, basis));
        let drift = OptionFuture::from((!self.review.restores()).then(|| boxed(|| self.report()))).await;
        let imports = self.placement.as_ref().map_or_default(|placement| self.grants.contracts(placement));
        let connectivity = self.connectivity();
        let inputs = match (&connectivity, self.known()) {
            (Some(connectivity), _) => values::placed(connectivity, self.addresses()),
            (None, Some(_)) => values::inputs(self.values(), |_| nev![Box::new(Unstarted) as Box<dyn Suppliers>]),
            (None, None) => values::inputs(self.values(), |_| nev![Box::new(Unread) as Box<dyn Suppliers>]),
        };
        let paths = connectivity.as_ref().map_or_default(Connectivity::caller_paths);
        drop(connectivity);
        let (is_shut_out, backup) = (self.inventory.excluded_operators().next().is_some(), self.environment.backup.as_ref());
        let coverage = Coverage::of(&self.intent.resources.instances, self.environment, self.known().unwrap_or(&Snapshot::default()));
        let mesh = self.mesh().map(ToString::to_string);
        let unencrypted = chain!(Note::unencrypted_imports(&imports), Note::unencrypted(&paths, mesh.as_deref()));
        let notes = unencrypted.chain(is_shut_out.then_some(Note::ClosedSsh)).chain(Note::unarchived(backup, &coverage)).collect::<Findings>();
        self.inventory.record(notes);
        self.inventory.paths = paths;

        let report = match &self.placement {
            Some(placement) => Plan { selection: placement.selection.clone(), choices: placement.choices.clone(), ..Plan::new(self.view, &placement.intent) },
            None => Plan::new(self.view, &self.intent),
        };
        let artifacts = self.artifacts.builds.artifacts.iter().filter(|(_, artifact)| !matches!(artifact.image, ImagePlan::Supplied(_)) || !artifact.supplies.is_empty());
        let report = Plan {
            imports,
            drift,
            artifacts: artifacts.map(|(app, artifact)| (app.clone(), artifact.into())).collect(),
            inputs,
            basis,
            schemas: self.artifacts.schemas.digests().collect(),
            archiving: backup.map(|backup| Box::new(report::Archiving { backup: backup.clone().into(), coverage })),
            images: self.artifacts.images.values().cloned().sorted_by_cached_key(PinnedImage::to_string).collect(),
            ..report
        };
        let is_open = !is_shut_out && !self.inventory.is_blocked();
        let Self { desired: Desired { planner, .. }, state, machines, inventory, artifacts, placement, external, .. } = self;
        match (state.filter(|_| basis.is_some()), placement) {
            (Some(state), Some(placement)) if is_open => {
                let assignment = Assignment { planner, placement, machines, works: BTreeMap::new(), contents: BTreeMap::new(), external };
                boxed(|| assignment.propose(report, inventory, artifacts, &state)).await
            }
            (state, _) => {
                let opening = state.filter(|_| is_shut_out && !report.lacks_archives()).map(|state| Planned::Opening(Box::new(Opening { planner, state })));
                Ok(Proposal { plan: Plan { inventory: Box::new(inventory), ..report }, state: opening.unwrap_or(Planned::Blocked), .. })
            }
        }
    }
}

impl<'project> Planner<'project> {
    async fn plan(mut self) -> Result<Proposal<'project>, DeploymentError> {
        let stored = boxed(|| self.recorded()).await?;
        let recorded = stored.as_ref().ok();
        let left_alone = recorded.filter(|_| self.review.restores()).map_or_default(|state| {
            let refused = state.waiting.iter().filter(|(_, release)| release.refused.is_some() && self.resumes(release)).map(|(app, _)| app.clone());
            state.rolling_apps().map(|app| Address::from(&app)).chain(refused).collect()
        });
        self.left_alone = left_alone;
        let intent = self.intent(recorded)?;
        let selection = self.within(intent.dependencies.select(&self.selecting(), &Evidence::default())?);
        let mut desired = Desired { planner: self, intent, selection, missing: Vec::new() };
        let (secrets, missing) = boxed(|| desired.secrets(recorded)).await;
        desired.missing = missing;
        desired.planner.operator = desired.planner.operator.with_secrets(secrets);
        desired.planner.grants = boxed(|| desired.operator.grants(recorded)).await;
        let mut draft = boxed(|| desired.draft(stored)).await?;
        boxed(|| draft.place()).await?;
        boxed(|| draft.observe()).await;
        boxed(|| draft.build()).await?;
        boxed(|| draft.propose()).await
    }
}

impl<'project> Assignment<'project> {
    async fn propose(mut self, report: Plan, mut inventory: Inventory, artifacts: Artifacts<'project>, state: &Snapshot) -> Result<Proposal<'project>, DeploymentError> {
        let (review, environment) = (self.review, self.environment);
        let given = match review.purpose {
            Purpose::Deliver(key) => key,
            Purpose::Execute(saved) => saved.key.as_ref(),
            Purpose::Release | Purpose::Save | Purpose::Drift | Purpose::Restore(_) | Purpose::Rotate(_) => None,
        };
        let key = state.key().or_else(|| given.cloned()).unwrap_or_else(Snapshot::fresh_key);
        let assembled = async {
            let known = artifacts.recovered.as_deref().unwrap_or(state);
            let works = Works { assignment: &self, inventory: &inventory, artifacts: &artifacts, state: known, key: &key };
            self.works = boxed(|| works.all()).await?;
            self.contents = self.planner.contents(&self.placement, &artifacts, state, &key)?;
            let (rollouts, forecast) = boxed(|| rollouts::forecast(&self, &inventory, state)).await?;
            inventory.record(forecast);
            inventory.record(boxed(|| clusters::answers(&self, &rollouts, state)).await);
            Ok::<_, DeploymentError>((rollouts, Planning::new(&self, &inventory, state, &Refusals::default()).proposed()?))
        };
        let (rollouts, Proposed { graph, scope, refusals, awaiting_restore }) = match assembled.await {
            Err(error) if review.is_drift() => {
                let drift = report.drift.map(|drift| drift::Report { unread: drift.unread.into_iter().chain(Unresolved::of(&error).into_iter().map(Into::into)).collect(), ..drift });
                return Ok(Proposal { plan: Plan { drift, inventory: Box::new(inventory), ..report }, state: Planned::Blocked, .. });
            }
            assembled => assembled?,
        };
        let scope = match (self.intended.restores(), review.machine()) {
            (true, _) if self.is_whole() && lost_machine::Awaited::of(state).is_empty() => restoring(&graph, state),
            (true, None) if !self.is_whole() => scope.writing([environment_address()]),
            (true | false, _) => scope,
        }
        .reading(state.moving.values());
        let (basis, reviewed) = match review.purpose {
            Purpose::Execute(saved) => (saved.compare(Some((&graph, &scope)), state)?, Some(saved.revision)),
            Purpose::Restore(revision) => (Basis::of(state, scope)?, revision),
            Purpose::Release | Purpose::Save | Purpose::Deliver(_) | Purpose::Drift | Purpose::Rotate(_) => (Basis::of(state, scope)?, None),
        };
        let has_server = |pool| environment.pool_members(pool).any(|machine| state.availability(machine).accepts_work());
        let awaited = artifacts.builds.awaited_pools(&graph).into_iter().filter(|(pool, _)| !has_server(*pool));
        let ordered = awaited.map(|(pool, apps)| Note::OrderedBuilder { pool: Address::from(pool), apps });
        let notes = resizes::notes(environment, &graph).into_iter().chain(ordered).collect::<Findings>();
        let mut deployment = Deployment { assignment: self, graph, artifacts, reviewed, basis, key, refusals };
        let executable = match review.purpose {
            Purpose::Execute(saved) => {
                saved.bind_schemas(Some(&deployment.graph), &mut deployment.artifacts.schemas)?;
                None
            }
            Purpose::Save | Purpose::Deliver(_) if !report.is_partial() && !inventory.is_partial() => {
                let executable = boxed(|| Executable::capture(&deployment, state)).await?;
                if let Purpose::Deliver(_) = review.purpose {
                    executable.bind_schemas(None, &mut deployment.artifacts.schemas)?;
                }
                Some(Box::new(executable))
            }
            Purpose::Release | Purpose::Save | Purpose::Deliver(_) | Purpose::Drift | Purpose::Restore(_) | Purpose::Rotate(_) => None,
        };
        inventory.record(notes);
        let plan = Plan {
            changes: Some(Disclosed::graph(deployment.graph.clone())),
            graph: Some(Kept(deployment.graph.clone())),
            awaiting_restore,
            drift: report.drift.map(|drift| drift.declaring(&deployment.graph, state)),
            rollouts,
            inventory: Box::new(inventory),
            ..report
        };
        Ok(Proposal { plan, executable, state: Planned::Ready(Box::new(deployment)), .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Operator<'run> {
    pub async fn plan<'plan>(&self, intended: &'plan Intended<'plan>, review: impl Into<Review<'plan>>) -> Result<Proposal<'plan>, DeploymentError>
    where 'run: 'plan {
        let planner = Planner::new(self.with_document(&intended.document)?, intended, review.into());
        let planning = self.run.observing(async || {
            tokio::select! {
                biased;
                proposal = boxed(|| planner.plan()) => proposal,
                Err(unread) = self.host.engine.release_identity() => Err(unread.into()),
            }
        });
        planning.await
    }
}

impl Snapshot {
    pub(crate) fn former_machines<'state>(&'state self, named: &'state Environment) -> impl Iterator<Item = &'state Machine> {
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
        let storage = storage.filter(|&(volume, on)| !direct.contains(on) || is_kept(volume)).map(|(_, on)| Address::from(StepKind::Machine(on)));
        let needed = stated.chain(self.former_machines(named).map(|held| Address::from(&held.id))).chain(storage).collect::<BTreeSet<_>>();
        let recorded = self.records.keys().filter(|address| address.kind() == Kind::Machine && self.is_borrowed(address)).cloned();
        let known = self.hosts.keys().map(Address::from).chain(recorded).unique();
        known.filter(move |address| !needed.contains(address) && (self.is_borrowed(address) || self.record(address).is_none_or(Record::is_vacant)))
    }
}

fn restoring(graph: &Graph<Infrastructure>, state: &Snapshot) -> Scope {
    let changed = writes(graph).flat_map(|change| change.part_of.iter().chain([&change.address])).map(|address| match StepKind::of(address) {
        Some(StepKind::Runtime(machine)) => StepKind::Machine(machine).into(),
        _ => claimed(address),
    });
    let unfinished = state.releases.unfinished().map(|(holder, _)| holder.clone());
    Scope::write(changed.chain(unfinished).chain(state.waiting.keys().cloned()).chain([environment_address()]))
        .reading(graph.iter().map(|change| change.address.clone()).chain([Segment::Artifacts.into(), Segment::Backup.into()]))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use executable::Executable;
pub use intended::Intended;
