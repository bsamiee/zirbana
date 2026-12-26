use core::{fmt, num::NonZero};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Seek,
};

use futures::{StreamExt, TryStreamExt, future::join, stream};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Archive, Repository, RepositoryError};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{id_of, labels};
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::ShareKind;
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{ArchiveReader, DatabaseCopy, Identity, archived_database};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_valkey::container::Engine;

use super::replacement::{Paused, Runtime, Writers, pause_writers, resume, runtime};
use super::{Archives, DataRestoration, Database, Source, data, databases, lost_machine, replacement};
use crate::disclosure::Withheld;
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::ownership::NAMESPACE;
use crate::plan::placement;
use crate::requests::backups::ArchiveId;
use crate::requests::{Phase, Progress};
use crate::rollout::{self, Applied};
use crate::services::ServiceTarget;
use crate::services::postgres::queues::session;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoration {
    pub id: Uuid,
    pub environment: Name,
    pub backend: Name,
    store: Withheld<Store>,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    pub restores: Vec<Restoring>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<DataRestoration>,
    pub(crate) replacement: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoring {
    pub database: Database,
    pub machine: Name,
    pub resources: BTreeSet<Address>,
    pub archive: Uuid,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub difference: Difference,
    pub target: Target,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Difference {
    Postgres { source_system: u64, reader: ArchiveReader, bytes: u64, required_bytes: u64, objects: Vec<ObjectDifference> },
    KeyValue { current_keys: u64, archived_keys: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDifference {
    pub object: String,
    pub archive: Value,
    pub current: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Target {
    Postgres { system: u64, oid: u32, limit: i32 },
    KeyValue { engine: Engine, container: String, volume: record::Retained },
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RestoredService")]
pub struct Restored {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub retained: Vec<Retained>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub verified: BTreeMap<String, VerifiedRestore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
}

impl Restored {
    fn complete(&self) -> bool { self.applied.as_ref().is_none_or(|applied| applied.outcome.failures.is_empty() && applied.outcome.withheld.is_empty()) }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> {
        self.applied.into_iter().flat_map(|applied| {
            let waiting = (!applied.outcome.withheld.is_empty()).then_some(DeploymentError::Unresolved("restored app activation"));
            applied.outcome.failures.into_iter().chain(waiting)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RetainedDatabase")]
pub struct Retained {
    pub database: Database,
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormerData {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub retained: Vec<Retained>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Forgotten {
    pub environment: Name,
    pub id: Uuid,
    pub removed: Vec<Retained>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Recovery {
    staging: Vec<Option<u32>>,
    prepared: BTreeMap<usize, Prepared>,
    paused: BTreeMap<Name, Paused>,
    stage: Stage,
    reservation: Uuid,
    #[serde(default)]
    owners: BTreeSet<Address>,
}

impl Recovery {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let paused = crate::state::renames::remap(self.paused, |machine, held| Ok((renames.name::<{ Kind::Machine }>(machine), held.renamed(renames))))?;
        Ok(Self { paused, owners: self.owners.renamed(renames), ..self })
    }
}

impl Rename for Restoration {
    fn renamed(self, renames: &Renames) -> Self {
        let restores = self
            .restores
            .into_iter()
            .map(|held| Restoring {
                machine: renames.name::<{ Kind::Machine }>(held.machine),
                resources: held.resources.renamed(renames),
                target: match held.target {
                    Target::KeyValue { engine, container, volume } => Target::KeyValue { engine, container, volume: volume.renamed(renames) },
                    postgres @ Target::Postgres { .. } => postgres,
                },
                ..held
            })
            .collect();
        Self { restores, resources: self.resources.renamed(renames), ..self }
    }
}

#[derive(Serialize, Deserialize)]
struct Prepared {
    oid: u32,
    comment: Option<String>,
    relay: RelayProgress,
    verified: VerifiedRestore,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    #[default]
    Preparing,
    Pausing,
    Sealing,
    Switching,
    Resuming,
    Aborting {
        reopen: bool,
    },
}

struct Cutover<'held> {
    operator: &'held Operator<'held>,
    state: &'held Snapshot,
    claim: &'held Claim,
    runtime: &'held BTreeMap<Name, Runtime<'held>>,
    bound: NonZero<usize>,
}

impl Cutover<'_> {
    fn service<'held>(&'held self, entry: &'held Restoring) -> Result<ServiceTarget<'held>, DeploymentError> {
        let docker = &self.runtime.get(&entry.machine).ok_or_else(|| refused(&entry.database, "its machine is unavailable"))?.docker;
        Ok(ServiceTarget { docker, project: &self.operator.project, stored: self.state.services.stored(&entry.database.instance)?, bound: self.bound })
    }

    async fn key_value(&self, entry: &Restoring, target: ServiceTarget<'_>, expected: Option<&str>) -> Result<String, DeploymentError> {
        let (id, mounted) = key_value_volume(self.state, target, &entry.database).await?;
        let engine = key_value(target.stored.ownership()?.engine);
        match &entry.target {
            Target::KeyValue { engine: reviewed, volume, .. } if expected.is_none_or(|expected| id == expected) && engine == Some(*reviewed) && mounted == *volume => Ok(id),
            _ => Err(refused(&entry.database, "the container, engine or data volume changed after review")),
        }
    }
}

struct Data<'restore> {
    entry: &'restore Restoring,
    target: ServiceTarget<'restore>,
    source: Source,
    file: File,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

pub(crate) async fn plan(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    selected: Option<&Database>,
    archive: ArchiveId,
    keep_until: Option<Timestamp>,
) -> Result<Restoration, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let (operator, state) = (&archives.operator, archives.operator.state().await?);
        lost_machine::ready(&state, archives.named)?;
        match pending(&state)? {
            Some((mut plan, recovery)) if plan.matches(selected, &archive) => {
                if matches!(recovery.stage, Stage::Switching) {
                    Box::pin(data::reconsider(run, &archives, &state, &mut plan.resources, keep_until)).await?;
                }
                return Ok(plan);
            }
            Some((plan, _)) => return Err(plan.unfinished()),
            None => data::ensure_idle(&state)?,
        }
        let keep_until = keep_until
            .or_else(|| archives.policy.schedule.map(|policy| super::lock_end(policy.keep)))
            .filter(|until| *until > Timestamp::now())
            .ok_or_else(|| refused(environment, "state a future time with --keep-until, or declare a backup schedule with keep"))?;
        let instances = placement(document, archives.named, &state.native())?.resources.instances;
        let lost_machine::Pins { databases: pinned, resources: pins } = lost_machine::pins(&state)?;
        let resources = match selected {
            None => data::lost_plans(run, &archives, &state, keep_until, &pins).await?,
            Some(_) => Vec::new(),
        };
        let is_replacement = selected.map_or(!pinned.is_empty() || !resources.is_empty(), |database| pinned.contains_key(database));
        let all = selected.is_none();
        let selected = databases(&instances).filter(|(database, _)| selected.map_or_else(|| !is_replacement || pinned.contains_key(database), |selected| selected == database));
        let groups = zirbana::errors::grouped::<_, _, BTreeSet<_>>(selected.filter(|(_, share)| !share.is_read()).map(|(database, share)| (database, [share.owner.clone()])));
        if all && let Some(missing) = pinned.keys().find(|db| !groups.contains_key(*db)) {
            return Err(refused(missing, "its lost database is no longer declared"));
        }
        (!(groups.is_empty() && resources.is_empty())).ok_or_else(|| refused(environment, "choose a deployed database or key-value store. Adopt an existing database before replacing it"))?;
        let repository = archives.repository().await?;
        let reading = stream::iter(groups).map(async |(database, declared)| {
            let machine = operator.machine_of(&database.instance, &state)?.ok_or_else(|| database.unmanaged())?.clone();
            let docker = operator.docker(Some(&machine), &state).await?;
            let held = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: run.parallel };
            let pin = pinned.get(&database);
            let affected = owners(&database, &state, pin, declared)?;
            let retained = pin.filter(|point| archive.matches(point.id, point.version.as_deref()));
            let archive = match retained {
                Some(recovery) => recovery.open(repository).await?,
                None => archive.find(repository, database.subject(), || DeploymentError::NoArchive(database.clone())).await?,
            };
            let (source, file) = open(repository, &archive).await?;
            let (target, difference) = changes(&state, held, &database, source, file).await?;
            Ok::<_, DeploymentError>(Restoring {
                database,
                machine,
                resources: affected,
                archive: archive.id,
                captured: archive.captured,
                difference,
                target,
                digest: archive.sha256,
                version: archive.version,
            })
        });
        let restores = reading.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration {
            id: Uuid::now_v7(),
            environment: environment.clone(),
            backend: document.backend.clone(),
            store: archives.store.clone().into(),
            keep_until,
            restores,
            resources,
            replacement: is_replacement,
        })
    })
    .await
}

impl Restoration {
    fn entry(&self, index: usize) -> Result<&Restoring, DeploymentError> { self.restores.get(index).ok_or_else(|| refused(self.id, format_args!("has no restoration for recorded entry {index}"))) }

    fn affected(&self) -> BTreeSet<Address> { self.restores.iter().flat_map(|entry| entry.resources.iter().cloned()).chain(self.resources.iter().map(|resource| resource.owner().clone())).collect() }

    fn machines(&self) -> BTreeSet<Name> { self.restores.iter().map(|entry| &entry.machine).chain(self.resources.iter().map(DataRestoration::machine)).cloned().collect() }

    fn matches(&self, selected: Option<&Database>, archive: &ArchiveId) -> bool {
        match selected {
            Some(database) => self.resources.is_empty() && matches!(self.restores.as_slice(), [entry] if entry.database == *database && archive.matches(entry.archive, entry.version.as_deref())),
            None => matches!(archive, ArchiveId::Latest),
        }
    }

    fn unfinished(&self) -> DeploymentError { refused(&self.environment, format_args!("restore {} is unfinished. Repeat its backup restore command or apply its saved plan", self.id)) }

    fn address(&self) -> Result<Address, DeploymentError> { address(self.id) }

    fn location(&self, index: usize, entry: &Restoring) -> String {
        match entry.target {
            Target::Postgres { .. } => format!("former_{}_{index}", self.id.simple()),
            Target::KeyValue { .. } => format!("{}/restore-{}/former", zirbana_valkey::container::DATA, self.id),
        }
    }

    fn retained(&self) -> Vec<Retained> { self.restores.iter().enumerate().map(|(index, entry)| Retained { database: entry.database.clone(), location: self.location(index, entry) }).collect() }
}

pub(super) fn refused(subject: impl fmt::Display, reason: impl fmt::Display) -> DeploymentError { DeploymentError::Destination { name: subject.to_string(), reason: reason.to_string() } }

fn address(id: Uuid) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{id}"))?))) }

fn pending(state: &Snapshot) -> Result<Option<(Restoration, Recovery)>, DeploymentError> {
    let active = state.records.iter().find_map(|(address, record)| matches!(address.segments(), [Segment::Backup, Segment::Snapshot(_)]).then(|| record.open()).flatten());
    active.map(|open| Ok((serde_path_to_error::deserialize(&open.work)?, open.receipt.as_ref().map(serde_path_to_error::deserialize).transpose()?.unwrap_or_default()))).transpose()
}

pub(super) fn accepted(state: &mut Snapshot, parent: &Address, resource: &DataRestoration) -> Result<(), DeploymentError> {
    let open = state.records.get_mut(parent).and_then(|record| record.latest.as_mut()).filter(|request| request.outcome.is_none()).ok_or(DeploymentError::Unresolved("integrated restore"))?;
    let mut plan = serde_path_to_error::deserialize::<_, Restoration>(&open.work)?;
    let prior = plan.resources.iter_mut().find(|entry| entry.former_archive() == resource.former_archive()).ok_or(DeploymentError::Unresolved("restore resource"))?;
    if prior != resource {
        prior.clone_from(resource);
        open.work = serde_json::to_value(plan)?;
    }
    Ok(())
}

pub(super) fn reserved(state: &Snapshot, database: &Database, id: Uuid, version: Option<&str>) -> Result<bool, DeploymentError> {
    Ok(pending(state)?.is_some_and(|(plan, _)| {
        plan.restores.iter().any(|entry| entry.database == *database && entry.archive == id && (entry.version.is_none() || version.is_none() || entry.version.as_deref() == version))
    }))
}

pub(super) fn resources(state: &Snapshot) -> Result<Vec<DataRestoration>, DeploymentError> { Ok(pending(state)?.map_or_default(|(plan, _)| plan.resources)) }

pub(crate) fn affected(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    Ok(pending(state)?.map_or_default(|(plan, recovery)| plan.affected().into_iter().chain(recovery.owners).collect()))
}

pub(super) fn reservation(state: &Snapshot) -> Result<Option<Uuid>, DeploymentError> { Ok(pending(state)?.map(|(_, recovery)| recovery.reservation)) }

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> { pending(state)?.map_or(Ok(()), |(plan, _)| Err(plan.unfinished())) }

async fn open(repository: &Repository, archive: &Archive) -> Result<(Source, File), DeploymentError> { Ok((archive.read_description()?, repository.download(archive).await?)) }

fn owners(database: &Database, state: &Snapshot, pin: Option<&lost_machine::PinnedArchive>, mut declared: BTreeSet<Address>) -> Result<BTreeSet<Address>, DeploymentError> {
    let ownership = state.services.stored(&database.instance)?.ownership()?;
    declared.extend(ownership.shares.iter().filter(|(name, _)| ownership.engine != ServiceEngine::Postgres || **name == database.name).map(|(_, owner)| owner.clone()));
    declared.extend(pin.into_iter().flat_map(|pin| pin.owners.iter().cloned()));
    Ok(declared)
}

impl Restoring {
    fn require_postgres(&self, copies: &BTreeMap<String, DatabaseCopy>) -> Result<(), DeploymentError> {
        let current = copies.get(&self.database.name);
        matches!(self.target, Target::Postgres { system, oid, limit } if current.is_some_and(|copy| copy.identity == (Identity { system, oid }) && copy.limit == limit))
            .ok_or_else(|| refused(&self.database, "its cluster, database or connection limit changed after review"))
    }

    async fn archive(&self, repository: &Repository) -> Result<Archive, DeploymentError> {
        let (database, id) = (&self.database, self.archive);
        let subject = database.subject();
        let archive = repository.find_version(&subject, id, self.version.as_deref()).await?.ok_or_else(|| RepositoryError::Missing { subject, id })?;
        ((&self.digest, self.captured, &self.version) == (&archive.sha256, archive.captured, &archive.version)).then_some(archive).ok_or_else(|| refused(database, "its archive changed after review"))
    }
}

async fn changes(state: &Snapshot, target: ServiceTarget<'_>, database: &Database, source: Source, file: File) -> Result<(Target, Difference), DeploymentError> {
    match (target.stored.ownership()?.engine, source) {
        (ServiceEngine::Postgres, Source::Postgres(snapshot)) if snapshot.database == database.name => {
            let server = target.postgres()?;
            let requested = [database.name.as_str()];
            let dump = tokio::task::spawn_blocking(move || archived_database(file)).await.map_err(std::io::Error::from)??;
            let (required_bytes, held) = join(dump.required_bytes(&server, &database.name), server.database_copies(&requested)).await;
            let (required_bytes, held) = both(required_bytes.map_err(DeploymentError::from), held.map_err(DeploymentError::from))?;
            let current = held.get(&database.name).ok_or_else(|| refused(database, "its database changed while being read"))?;
            let Identity { system, oid } = current.identity;
            server.system.is_none_or(|recorded| recorded == system).ok_or_else(|| refused(database, "its recorded cluster changed"))?;
            let live = Box::pin(server.inventory(&database.name)).await?;
            let objects = dump.inventory.changes(&live).map(|changed| ObjectDifference { object: changed.object, archive: changed.expected, current: changed.actual }).collect();
            let difference = Difference::Postgres { source_system: snapshot.system, reader: dump.reader, bytes: dump.bytes, required_bytes, objects };
            Ok((Target::Postgres { system, oid, limit: current.limit }, difference))
        }
        (engine @ (ServiceEngine::Valkey | ServiceEngine::Redis), Source::Valkey(dataset)) if database.name == "0" && key_value(engine) == Some(dataset.engine) => {
            let (container, volume) = key_value_volume(state, target, database).await?;
            let image = target.docker.image_of(&container).await?;
            let namespace = NAMESPACE;
            let measuring = dataset.engine.sample(target.docker, &container);
            let loading = dataset.rehearse(target.docker, &namespace, image.id.as_ref(), file.into());
            let (current, archived) = tokio::join!(measuring, loading);
            let (current, archived_keys) = both(current.map_err(DeploymentError::from), archived.map_err(DeploymentError::from))?;
            let current_keys = current.databases.values().filter_map(|stats| stats.get("keys")).sum();
            Ok((Target::KeyValue { engine: dataset.engine, container, volume }, Difference::KeyValue { current_keys, archived_keys }))
        }
        _ => Err(refused(database, "the archive belongs to a different engine or database")),
    }
}

async fn key_value_volume(state: &Snapshot, target: ServiceTarget<'_>, database: &Database) -> Result<(String, record::Retained), DeploymentError> {
    let (point, volume) = state.service_volume(&database.instance).ok_or_else(|| database.unmanaged())?;
    let directory = volume.backing.as_ref().map(|backing| crate::storage::volume_path(state, &backing.disk, &backing.directory)).transpose()?;
    let name = target.container();
    let (current, mounted) = join(target.docker.container(&name), target.docker.volume(&volume.volume)).await;
    let (current, mounted) = both(current.map_err(DeploymentError::from), mounted.map_err(DeploymentError::from))?;
    let current = current.ok_or(DockerError::Missing { subject: name })?;
    let mounted = mounted.ok_or_else(|| refused(database, "its durable data volume is unavailable"))?;
    volume.refusal(point, Some(&mounted)).map_or(Ok(()), |reason| Err(refused(database, reason)))?;
    let data = current.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some(zirbana_valkey::container::DATA));
    (target.project.owns(labels(&current)) && target.project.owns_volume(&mounted, directory.as_deref()) && data.and_then(|mount| mount.name.as_ref()) == Some(&volume.volume))
        .ok_or_else(|| refused(database, "its container does not mount the recorded data volume"))?;
    Ok((id_of(&current)?.to_owned(), record::Retained { created: record::created(&mounted), ..volume.clone() }))
}

const fn key_value(engine: ServiceEngine) -> Option<Engine> {
    match engine {
        ServiceEngine::Redis => Some(Engine::Redis),
        ServiceEngine::Valkey => Some(Engine::Valkey),
        _ => None,
    }
}

// --- [CUTOVER]

impl Restoration {
    fn require_placement(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        self.restores.iter().try_for_each(|entry| (state.home(&entry.database.instance) == Some(&entry.machine)).ok_or_else(|| refused(&entry.database, "its placement changed after review")))
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let archives = Archives::open(run, document, &self.environment, host).await?;
        (self.backend == document.backend && self.store == archives.store.clone().into()).ok_or_else(|| refused(&self.environment, "the backend or archive store changed after review"))?;
        let operator = &archives.operator;
        operator
            .reviewed(run, zirbana_state::Scope::everything(), format_args!("backup restore {} {}", self.environment, self.id), async |review| {
                let state = review.state();
                lost_machine::ready(&state, archives.named)?;
                let address = self.address()?;
                let result = |applied, verified| Restored { restoration: self.clone(), retained: self.retained(), verified, applied };
                match state.record(&address) {
                    Some(held) if held.removed().is_some() => return Err(refused(self.id, "its former data was already retired")),
                    Some(held) if let Some(done) = &held.standing => {
                        let verified = state.output(&address, "verified")?.unwrap_or_default();
                        return (done.work == serde_json::to_value(&self)?).then(|| result(None, verified)).ok_or_else(|| refused(self.id, "a different restore already completed under this ID"));
                    }
                    _ => (),
                }
                crate::rotation::ensure_idle(&state, &self.environment)?;
                let placement = placement(document, archives.named, &state.native())?;
                let affected = self.affected();
                let writers = Writers::for_data(&state, &placement.dependencies, &affected, self.machines());
                let (mut recovery, resumed) = match pending(&state)? {
                    Some((mut plan, held)) if plan.id == self.id && data::revises(&self.resources, &plan.resources) => {
                        plan.resources.clone_from(&self.resources);
                        (self == plan).ok_or_else(|| plan.unfinished())?;
                        (held, true)
                    }
                    Some((plan, _)) => return Err(plan.unfinished()),
                    None => {
                        data::ensure_idle(&state)?;
                        (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
                        let awaiting = lost_machine::awaiting(&state)?;
                        let recovering = !awaiting.is_disjoint(&affected);
                        (self.replacement == recovering).ok_or_else(|| refused(&self.environment, "the machine recovery changed after review"))?;
                        let owners = if recovering {
                            let daemons = writers.machines.iter().map(|machine| Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons));
                            writers.owners.iter().cloned().chain(daemons).collect()
                        } else {
                            BTreeSet::new()
                        };
                        (Recovery { reservation: Uuid::new_v4(), owners, ..Recovery::default() }, false)
                    }
                };
                self.require_placement(&state)?;
                let claim = review.claim;
                let runtime = runtime(operator, &state, claim, run.parallel, &writers.machines).await?;
                let cutover = Cutover { operator, state: &state, claim, runtime: &runtime, bound: run.parallel };
                if !resumed {
                    let shares = databases(&placement.resources.instances).filter(|(_, share)| !share.is_read());
                    let mut groups = zirbana::errors::grouped::<_, _, BTreeSet<_>>(shares.map(|(database, share)| (database, [share.owner.clone()])));
                    let pins = lost_machine::pins(&state)?;
                    self.restores.iter().try_for_each(|entry| {
                        let database = &entry.database;
                        let changed = || refused(database, "its ownership changed after review");
                        let declared = groups.remove(database).ok_or_else(changed)?;
                        (entry.resources == owners(database, &state, pins.databases.get(database), declared)?).ok_or_else(changed)
                    })?;
                    self.resources.iter().try_for_each(|resource| resource.require_placement(&archives, &state))?;
                    if state.renaming() {
                        let repository = archives.repository().await?;
                        let databases = stream::iter(&self.restores).map(async |entry| {
                            entry.archive(repository).await?;
                            let target = cutover.service(entry)?;
                            match &entry.target {
                                Target::Postgres { .. } => entry.require_postgres(&target.postgres()?.database_copies(&[&entry.database.name]).await?),
                                Target::KeyValue { container, .. } => cutover.key_value(entry, target, Some(container)).await.map(drop),
                            }
                        });
                        databases.buffered(run.parallel.get()).try_collect::<()>().await?;
                        stream::iter(&self.resources).map(async |resource| resource.source(repository).await.map(drop)).buffered(run.parallel.get()).try_collect::<()>().await?;
                    }
                }
                review.accept().await?;
                if !resumed {
                    let work = serde_json::to_value(&self)?;
                    let receipt = serde_json::to_value(&recovery)?;
                    let repository = archives.repository().await?;
                    let databases = self.restores.iter().map(async |entry| {
                        let archive = entry.archive(repository).await?;
                        repository.reserve_subject(&archive.subject, recovery.reservation).await?;
                        Ok::<_, DeploymentError>(repository.reserve(&archive, recovery.reservation).await?)
                    });
                    let resources = self.resources.iter().map(|resource| resource.reserve(repository, recovery.reservation));
                    let reserving = stream::iter(databases.map(futures::future::Either::Left).chain(resources.map(futures::future::Either::Right)));
                    let failures = reserving.buffer_unordered(run.parallel.get()).filter_map(async |reservation| reservation.err()).collect::<Vec<_>>().await;
                    if let Err(error) = DeploymentError::all(failures) {
                        return DeploymentError::cleaned(Err(error), self.release(repository, recovery.reservation, run.parallel).await);
                    }
                    claim.record(&address, |held| held.intend(&address, Action::Run, work, receipt, None)).await??;
                }
                run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed } });
                let declared = databases(&placement.resources.instances).filter_map(|(database, share)| matches!(share.kind, ShareKind::Database { .. }).then_some(database)).collect();
                let applied = Box::pin(self.execute(run, &archives, &cutover, &writers, &mut recovery, &declared)).await?;
                let verified = recovery.prepared.into_iter().map(|(index, copy)| Ok((self.entry(index)?.database.to_string(), copy.verified))).collect::<Result<_, DeploymentError>>()?;
                let result = result(applied, verified);
                if result.complete() {
                    let outputs = Outputs::default().with("retained", &result.retained)?.with("verified", &result.verified)?;
                    claim.record(&address, |held| held.complete(outputs)).await?;
                    run.progressed(Progress::Change { address, phase: Phase::Completed });
                }
                Ok(result)
            })
            .await
    }

    async fn record(&self, claim: &Claim, recovery: &Recovery) -> Result<(), DeploymentError> {
        let receipt = serde_json::to_value(recovery)?;
        claim
            .record(&self.address()?, |held| {
                let open = held.latest.as_mut().filter(|held| held.outcome.is_none()).ok_or(DeploymentError::Unresolved("restore"))?;
                open.receipt = Some(receipt);
                Ok(())
            })
            .await?
    }

    async fn execute(
        &self,
        run: &Run,
        archives: &Archives<'_>,
        cutover: &Cutover<'_>,
        writers: &Writers,
        recovery: &mut Recovery,
        declared: &BTreeSet<Database>,
    ) -> Result<Option<Applied>, DeploymentError> {
        let claim = cutover.claim;
        let repository = archives.repository().await?;
        let resumed = matches!(recovery.stage, Stage::Switching);
        let prepared = match recovery.stage {
            Stage::Resuming => return Box::pin(self.finish(run, archives, cutover, recovery, repository)).await,
            Stage::Aborting { .. } => Err(refused(self.id, "resuming cleanup of the refused restore")),
            Stage::Preparing | Stage::Pausing | Stage::Sealing | Stage::Switching =>
                async {
                    if matches!(recovery.stage, Stage::Preparing) {
                        for (index, entry) in self.restores.iter().enumerate() {
                            let target = cutover.service(entry)?;
                            let archive = entry.archive(repository).await?;
                            let (source, file) = open(repository, &archive).await?;
                            claim.admit().await?;
                            let staged = self.stage(index, Data { entry, target, source, file }, cutover, recovery).await?;
                            if let Some(prepared) = staged {
                                recovery.prepared.insert(index, prepared);
                                self.record(claim, recovery).await?;
                            }
                        }
                        recovery.stage = Stage::Pausing;
                    }
                    if !resumed {
                        (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
                        self.admit_exchanges(cutover, recovery).await?;
                    }
                    let active = writers.participants(cutover.runtime, cutover.operator, cutover.state, run.parallel).await?;
                    active.into_iter().for_each(|(machine, active)| recovery.paused.entry(machine).or_default().extend(active));
                    self.record(claim, recovery).await?;
                    pause_writers(cutover.runtime, &recovery.paused, claim).await?;
                    if matches!(recovery.stage, Stage::Pausing) {
                        recovery.stage = Stage::Sealing;
                        self.record(claim, recovery).await?;
                    }
                    self.connections(cutover, recovery, false).await?;
                    self.receipts(cutover, &recovery.prepared, declared).await
                }
                .await,
        };
        if let Err(error) = prepared {
            if resumed {
                return Err(error);
            }
            let reopen = matches!(recovery.stage, Stage::Sealing | Stage::Aborting { reopen: true });
            recovery.stage = Stage::Aborting { reopen };
            let cleanup = async {
                self.record(claim, recovery).await?;
                if reopen {
                    self.connections(cutover, recovery, true).await?;
                }
                resume(cutover.runtime, &recovery.paused, &recovery.owners, claim).await?;
                self.abandon(cutover, recovery).await?;
                self.release(repository, recovery.reservation, run.parallel).await?;
                claim.record(&self.address()?, |held| held.reject(error.to_string())).await?;
                Ok(())
            }
            .await;
            return DeploymentError::cleaned(Err(error), cleanup);
        }
        recovery.stage = Stage::Switching;
        self.record(claim, recovery).await?;
        for (index, entry) in self.restores.iter().enumerate() {
            let address = entry.resources.first().cloned().unwrap_or_else(|| cutover.state.services.address(&entry.database.instance));
            run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed } });
            claim.admit().await?;
            self.exchange(index, entry, cutover, recovery.prepared.get(&index)).await?;
            run.progressed(Progress::Change { address, phase: Phase::Completed });
        }
        let parent = self.address()?;
        for resource in &self.resources {
            run.progressed(Progress::Change { address: resource.owner().clone(), phase: Phase::Started { request: self.id, resumed } });
            Box::pin(resource.restore_in_claim(run, archives, &claim.state(), data::Execution::Integrated { claim, parent: &parent })).await?;
            run.progressed(Progress::Change { address: resource.owner().clone(), phase: Phase::Completed });
        }
        recovery.stage = Stage::Resuming;
        self.record(claim, recovery).await?;
        Box::pin(self.finish(run, archives, cutover, recovery, repository)).await
    }

    async fn release(&self, repository: &Repository, request: Uuid, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let databases = self.restores.iter().map(async |entry| repository.release(&entry.database.subject(), request).await.map_err(DeploymentError::from));
        let resources = self.resources.iter().map(|resource| resource.release(repository, request));
        let releasing = stream::iter(databases.map(futures::future::Either::Left).chain(resources.map(futures::future::Either::Right)));
        DeploymentError::all(releasing.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }

    async fn finish(&self, run: &Run, archives: &Archives<'_>, cutover: &Cutover<'_>, recovery: &Recovery, repository: &Repository) -> Result<Option<Applied>, DeploymentError> {
        let (operator, claim) = (cutover.operator, cutover.claim);
        self.connections(cutover, recovery, true).await?;
        self.release(repository, recovery.reservation, run.parallel).await?;
        let restored = self.restores.iter().map(|entry| entry.database.clone()).collect();
        let resources = self.resources.iter().map(|resource| resource.owner().clone()).collect();
        lost_machine::recovered(claim, repository, &restored, &resources).await?;
        let current = claim.state();
        let dependencies = placement(operator.document, archives.named, &current.native())?.dependencies;
        let blocked = replacement::writers(&current, &dependencies)?.into_keys().collect::<BTreeSet<_>>();
        let excluded = &blocked | &recovery.owners;
        let applied = Box::pin(rollout::recover(run, operator.document, &self.environment, operator.host, claim, &recovery.owners)).await;
        DeploymentError::cleaned(applied, resume(cutover.runtime, &recovery.paused, &excluded, claim).await)
    }

    async fn stage(&self, index: usize, Data { entry, target, source, mut file }: Data<'_>, cutover: &Cutover<'_>, recovery: &mut Recovery) -> Result<Option<Prepared>, DeploymentError> {
        let claim = cutover.claim;
        match (&entry.target, source, &entry.difference) {
            (Target::Postgres { system, .. }, Source::Postgres(snapshot), Difference::Postgres { .. }) if snapshot.database == entry.database.name => {
                let server = target.postgres()?;
                let candidate = candidate(self.id, index);
                let copies = server.database_copies(&[&candidate, &entry.database.name]).await?;
                entry.require_postgres(&copies)?;
                let marker = format!("{} {} {}", self.id, entry.archive, entry.digest);
                let staging = recovery.staging.get(index).copied().flatten().map(|oid| Identity { system: *system, oid });
                match (copies.get(&candidate), recovery.prepared.get(&index)) {
                    (Some(copy), known) if Some(copy.identity) == staging && copy.limit == 0 && copy.comment.as_deref() == Some(marker.as_str()) => match known {
                        Some(known) if known.oid == copy.identity.oid => Ok(None),
                        None => Self::prepared(target, &candidate, file, copy.identity, &marker, None).await.map(Some),
                        Some(_) => Err(refused(&entry.database, "its staged database identity changed")),
                    },
                    (None, None) => {
                        let identity = match staging {
                            Some(identity) => identity,
                            None => {
                                let identity = server.recovery_identity(*system).await?;
                                recovery.staging.push(Some(identity.oid));
                                self.record(claim, recovery).await?;
                                identity
                            }
                        };
                        claim.admit().await?;
                        let verified = Box::pin(server.stage_recovery(tokio::fs::File::from_std(file.try_clone()?), &candidate, &marker, identity)).await?;
                        Self::prepared(target, &candidate, file, identity, &marker, Some(verified)).await.map(Some)
                    }
                    _ => Err(refused(&entry.database, "its recovered database changed during preparation")),
                }
            }
            (Target::KeyValue { engine, container, .. }, Source::Valkey(dataset), Difference::KeyValue { .. }) if *engine == dataset.engine => {
                cutover.key_value(entry, target, Some(container)).await?;
                let image = target.docker.image_of(container).await?;
                dataset.rehearse(target.docker, &NAMESPACE, image.id.as_ref(), file.try_clone()?.into()).await?;
                if recovery.staging.len() == index {
                    recovery.staging.push(None);
                    self.record(claim, recovery).await?;
                }
                file.rewind()?;
                dataset.engine.stage_restore(target.docker, &NAMESPACE, container, &self.id.to_string(), file.into()).await?;
                Ok(None)
            }
            _ => Err(refused(&entry.database, "the archive changed after review")),
        }
    }

    async fn prepared(target: ServiceTarget<'_>, candidate: &str, mut file: File, identity: Identity, marker: &str, verified: Option<VerifiedRestore>) -> Result<Prepared, DeploymentError> {
        let server = target.postgres()?;
        let copies = server.database_copies(&[candidate]).await?;
        let oid = copies
            .get(candidate)
            .filter(|copy| copy.identity == identity && copy.comment.as_deref() == Some(marker) && copy.limit == 0)
            .ok_or_else(|| refused(candidate, "the recovered database is unavailable or changed"))?
            .identity
            .oid;
        let archive = tokio::task::spawn_blocking(move || {
            file.rewind()?;
            archived_database(file)
        })
        .await
        .map_err(std::io::Error::from)??;
        let verified = match verified {
            Some(verified) => verified,
            None => archive.inventory.verify(&Box::pin(server.inventory(candidate)).await?)?,
        };
        let schema = Schema::default();
        let relay = session(server.endpoints, candidate, async |connection| schema.relay_progress(connection).await).await?;
        Ok(Prepared { oid, comment: archive.comment().map(str::to_owned), relay, verified })
    }

    async fn admit_exchanges(&self, cutover: &Cutover<'_>, recovery: &Recovery) -> Result<(), DeploymentError> {
        let allowing = stream::iter(recovery.prepared.keys()).map(async |&index| {
            let entry = self.entry(index)?;
            let target = cutover.service(entry)?;
            let (candidate, former) = (candidate(self.id, index), self.location(index, entry));
            Ok::<_, DeploymentError>(target.postgres()?.admit_exchange(&candidate, &entry.database.name, &former).await?)
        });
        allowing.buffered(cutover.bound.get()).try_collect::<Vec<_>>().await.map(drop)
    }

    async fn connections(&self, cutover: &Cutover<'_>, recovery: &Recovery, reopen: bool) -> Result<(), DeploymentError> {
        let connecting = stream::iter(&recovery.prepared).then(async |(&index, prepared)| {
            let entry = self.entry(index)?;
            let Target::Postgres { system, oid, limit } = entry.target else { return Err(refused(&entry.database, "has no PostgreSQL restoration")) };
            let target = cutover.service(entry)?;
            let server = target.postgres()?;
            let database = &entry.database.name;
            let held = server.database_copies(&[database]).await?;
            let current = held
                .get(database)
                .filter(|copy| {
                    copy.identity.system == system
                        && match recovery.stage {
                            Stage::Resuming => copy.identity.oid == prepared.oid,
                            Stage::Switching => [oid, prepared.oid].contains(&copy.identity.oid),
                            _ => copy.identity.oid == oid,
                        }
                })
                .ok_or_else(|| refused(&entry.database, "its cluster or database changed during the restore"))?;
            if !reopen || current.limit != limit {
                [0, limit].contains(&current.limit).ok_or_else(|| refused(&entry.database, "its connection limit changed during the restore"))?;
                cutover.claim.admit().await?;
                server.restore_connections(database, current.identity, if reopen { limit } else { 0 }).await?;
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::all(connecting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn exchange(&self, index: usize, entry: &Restoring, cutover: &Cutover<'_>, prepared: Option<&Prepared>) -> Result<(), DeploymentError> {
        let target = cutover.service(entry)?;
        let serving = &entry.database.name;
        match &entry.target {
            Target::Postgres { system, oid, .. } => {
                let (candidate, former) = (candidate(self.id, index), self.location(index, entry));
                let server = target.postgres()?;
                let previous = Identity { system: *system, oid: *oid };
                let ids = server.database_copies(&[serving, &candidate, &former]).await?;
                let restored = prepared.ok_or_else(|| refused(&entry.database, "no recovered database was recorded"))?;
                let marker = format!("{} {} {}", self.id, entry.archive, entry.digest);
                match (ids.get(serving), ids.get(&candidate), ids.get(&former)) {
                    (Some(current), None, Some(old)) if current.identity.oid == restored.oid && old.identity == previous => Ok(()),
                    (Some(current), Some(copy), None) if current.identity == previous && copy.identity.oid == restored.oid && copy.limit == 0 && copy.comment.as_deref() == Some(marker.as_str()) =>
                        Ok(Box::pin(server.replace((&candidate, restored.oid), (serving, previous), &former, restored.comment.as_deref())).await?),
                    _ => Err(refused(&entry.database, "live, recovered or former database changed during the restore")),
                }
            }
            Target::KeyValue { engine, container, .. } => {
                cutover.key_value(entry, target, Some(container)).await?;
                Ok(engine.install_restore(target.docker, &NAMESPACE, container, &self.id.to_string()).await?)
            }
        }
    }
}

fn candidate(id: Uuid, index: usize) -> String { format!("copy_{}_{index}", id.simple()) }

impl Restoration {
    async fn receipts(&self, cutover: &Cutover<'_>, prepared: &BTreeMap<usize, Prepared>, declared: &BTreeSet<Database>) -> Result<(), DeploymentError> {
        if prepared.is_empty() {
            return Ok(());
        }
        let (operator, state, runtime, bound) = (cutover.operator, cutover.state, cutover.runtime, cutover.bound);
        let selected = prepared.iter().map(|(&index, copy)| Ok((&self.entry(index)?.database, &copy.relay))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let historical = state
            .stored()
            .filter_map(|(name, _)| {
                let held = state.services.instances.get(name)?.ownership.as_ref()?;
                (held.engine == ServiceEngine::Postgres).then_some((name, held))
            })
            .flat_map(|(instance, held)| held.shares.keys().map(|name| Database { instance: instance.clone(), name: name.clone() }));
        let postgres = declared.iter().chain(selected.keys().copied()).cloned().chain(historical).collect::<BTreeSet<_>>();
        let reading = stream::iter(postgres).map(async |database| {
            let machine = state.home(&database.instance).ok_or_else(|| database.unmanaged())?;
            let docker = &runtime.get(machine).ok_or_else(|| refused(machine, "cannot read relay receipts"))?.docker;
            let target = ServiceTarget { docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound };
            let schema = Schema::default();
            let current = session(target.postgres()?.endpoints, &database.name, async |connection| schema.relay_progress(connection).await).await?;
            let proposed = selected.get(&database).copied();
            if proposed.is_some_and(|copy| copy.behind(&current)) {
                return Err(refused(&database, "the archive predates live relay receipts or pruned outbox messages"));
            }
            Ok::<_, DeploymentError>((database.to_string(), (current, proposed)))
        });
        let complete: BTreeMap<_, _> = reading.buffered(bound.get()).try_collect().await?;
        let origins = complete
            .iter()
            .filter_map(|(database, (live, restored))| Some((database, live, (*restored)?)))
            .flat_map(|(database, live, restored)| live.origin.into_iter().chain(restored.origin).map(move |origin| (origin, (database, restored))))
            .collect::<BTreeMap<_, _>>();
        let failures = complete.iter().flat_map(|(database, (current, restored))| {
            let (complete, origins) = (&complete, &origins);
            let source = restored.unwrap_or(current);
            let outgoing = source.outgoing.iter().filter_map(move |(queue, sent)| {
                let peer = sent.destination.as_ref().and_then(|destination| complete.get(destination));
                let affected = restored.is_some() || peer.is_some_and(|(_, next)| next.is_some());
                let destination = peer.map(|(live, next)| next.unwrap_or(live));
                (affected && source.crosses(queue, sent, destination)).then(|| refused(database, format_args!("the archive cannot reconcile relay receipts for {queue}")))
            });
            let incoming = source.receipts.iter().flat_map(move |(&origin, queues)| {
                queues.iter().filter_map(move |(queue, &position)| {
                    let (sender, proposed) = origins.get(&origin)?;
                    (!proposed.covers(origin, queue, database, position)).then(|| refused(sender, format_args!("the archive omits a receipt for {queue} on {database}")))
                })
            });
            outgoing.chain(incoming)
        });
        DeploymentError::all(failures)
    }

    async fn abandon(&self, cutover: &Cutover<'_>, recovery: &Recovery) -> Result<(), DeploymentError> {
        let dropping = stream::iter(self.restores.iter().zip(&recovery.staging).enumerate()).then(async |(index, (entry, &staging))| {
            let target = cutover.service(entry)?;
            cutover.claim.admit().await?;
            match (&entry.target, staging) {
                (Target::Postgres { system, .. }, Some(oid)) => {
                    let server = target.postgres()?;
                    let candidate = candidate(self.id, index);
                    let marker = format!("{} {} {}", self.id, entry.archive, entry.digest);
                    server.discard_staged_recovery(&candidate, &marker, Identity { system: *system, oid }).await?;
                }
                (Target::KeyValue { engine, container, .. }, None) => {
                    cutover.key_value(entry, target, Some(container)).await?;
                    engine.forget(target.docker, &NAMESPACE, container, &self.id.to_string()).await?;
                }
                _ => return Err(refused(&entry.database, "its staged database identity changed")),
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::all(dropping.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
        Ok(())
    }
}

// --- [RETENTION]

pub(crate) fn retaining(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    ensure_idle(state)?;
    data::ensure_idle(state)?;
    let now = Timestamp::now();
    let mut retained = BTreeSet::new();
    for (address, record) in &state.records {
        if let [Segment::Backup, Segment::Snapshot(_)] = address.segments()
            && let Some(held) = &record.standing
        {
            let plan = serde_path_to_error::deserialize::<_, Restoration>(&held.work)?;
            for entry in plan.restores.iter().filter(|_| plan.keep_until > now) {
                let name = &entry.database.instance;
                retained.insert(state.services.address(name));
                if let Some((point, volume)) = state.service_volume(name) {
                    retained.insert(point.replica.owner.clone());
                    retained.extend(volume.backing.iter().map(|mount| Address::from(&mount.disk)));
                }
            }
        }
    }
    Ok(retained)
}

pub(crate) async fn former(run: &Run, document: &Document, environment: &Name, host: &Host, id: Uuid) -> Result<FormerData, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let restoration = recorded(&state, id)?;
    (!restoration.restores.is_empty()).then_some(()).ok_or_else(|| refused(id, "its former data is held in resource archives"))?;
    let retained = restoration.retained();
    Ok(FormerData { restoration, retained })
}

fn recorded(state: &Snapshot, id: Uuid) -> Result<Restoration, DeploymentError> {
    let address = address(id)?;
    let held = state.record(&address).and_then(|record| record.standing.as_ref()).ok_or_else(|| refused(id, "has no retained former data"))?;
    Ok(serde_path_to_error::deserialize(&held.work)?)
}

impl FormerData {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Forgotten, DeploymentError> {
        let Self { restoration, retained } = self;
        (restoration.backend == document.backend && retained == restoration.retained()).ok_or_else(|| refused(restoration.id, "the retained data changed after review"))?;
        let named = crate::plan::environment(document, &restoration.environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        operator
            .reviewed(run, zirbana_state::Scope::everything(), format_args!("backup forget {} {}", restoration.environment, restoration.id), async |review| {
                let state = review.state();
                ensure_idle(&state)?;
                data::ensure_idle(&state)?;
                let address = restoration.address()?;
                let work = serde_json::to_value(&restoration)?;
                let result = || Forgotten { environment: restoration.environment.clone(), id: restoration.id, removed: restoration.retained() };
                let removed = state.record(&address).filter(|held| held.removed().is_some()).and_then(|held| held.latest.as_ref());
                if removed.is_some_and(|removed| removed.work == work) {
                    return Ok(result());
                }
                let current = recorded(&state, restoration.id)?;
                (current == restoration).ok_or_else(|| refused(restoration.id, "the retained data changed after review"))?;
                (Timestamp::now() >= current.keep_until).then_some(()).ok_or_else(|| refused(current.id, format_args!("keeps its former data until {}", current.keep_until)))?;
                let machines = current.restores.iter().map(|entry| entry.machine.clone()).collect();
                current.require_placement(&state)?;
                let claim = review.claim;
                let runtime = runtime(&operator, &state, claim, run.parallel, &machines).await?;
                let cutover = Cutover { operator: &operator, state: &state, claim, runtime: &runtime, bound: run.parallel };
                if state.renaming() {
                    let verifying = stream::iter(current.restores.iter().enumerate()).map(async |(index, entry)| {
                        let target = cutover.service(entry)?;
                        match &entry.target {
                            Target::Postgres { system, oid, .. } => {
                                let former = current.location(index, entry);
                                let copies = target.postgres()?.database_copies(&[&former]).await?;
                                copies
                                    .get(&former)
                                    .is_none_or(|copy| copy.identity == (Identity { system: *system, oid: *oid }))
                                    .ok_or_else(|| refused(&entry.database, "its former database changed after review"))
                            }
                            Target::KeyValue { .. } => cutover.key_value(entry, target, None).await.map(drop),
                        }
                    });
                    verifying.buffered(run.parallel.get()).try_collect::<()>().await?;
                }
                review.accept().await?;
                for (index, entry) in current.restores.iter().enumerate() {
                    let target = cutover.service(entry)?;
                    claim.admit().await?;
                    match &entry.target {
                        Target::Postgres { system, oid, .. } => {
                            target.postgres()?.discard_recovery(&current.location(index, entry), Identity { system: *system, oid: *oid }).await?;
                        }
                        Target::KeyValue { engine, .. } => {
                            let container = cutover.key_value(entry, target, None).await?;
                            engine.forget(target.docker, &NAMESPACE, &container, &current.id.to_string()).await?;
                        }
                    }
                }
                claim
                    .record(&address, |held| {
                        held.intend(&address, Action::Remove, work, Value::Null, None)?;
                        held.complete(Outputs::default());
                        Ok::<_, DeploymentError>(())
                    })
                    .await??;
                Ok(result())
            })
            .await
    }
}

// --- [REPORTS]

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restore {} in {}. During the exchange, writers and the outbox relay stop", self.id, self.environment)?;
        self.restores.iter().try_for_each(|entry| {
            writeln!(out, "{} on {} from {} at {}", entry.database, entry.machine, super::archive_id(entry.archive, entry.version.as_deref()), entry.captured)?;
            entry.resources.iter().try_for_each(|resource| writeln!(out, "  {resource}"))?;
            match &entry.difference {
                Difference::Postgres { source_system, reader, bytes, required_bytes, objects } => {
                    writeln!(out, "  Cluster {source_system}, {bytes} bytes. Requires {reader} and {required_bytes} free bytes including WAL")?;
                    objects.iter().try_for_each(|diff| writeln!(out, "  {} changes from {} to {}", diff.object, diff.current, diff.archive))
                }
                Difference::KeyValue { current_keys, archived_keys } => writeln!(out, "  {current_keys} live keys, {archived_keys} keys in the restored archive"),
            }
        })?;
        self.resources.iter().try_for_each(|resource| writeln!(out, "{resource}"))?;
        writeln!(out, "Former data stays until at least {}", self.keep_until)
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restored {} in {}", self.restoration.id, self.restoration.environment)?;
        self.verified.iter().try_for_each(|(database, verified)| verified.changed.iter().try_for_each(|difference| writeln!(out, "  {database} {difference}")))?;
        self.retained.iter().try_for_each(|held| writeln!(out, "  {} keeps its former data at {} until at least {}", held.database, held.location, self.restoration.keep_until))?;
        self.restoration
            .resources
            .iter()
            .try_for_each(|resource| writeln!(out, "  {} keeps its former data in archive {} until at least {}", resource.owner(), resource.former_archive(), self.restoration.keep_until))?;
        self.applied.iter().try_for_each(|applied| write!(out, "{applied}"))
    }
}

impl fmt::Display for FormerData {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Former data from {} in {} can be removed after {}", self.restoration.id, self.restoration.environment, self.restoration.keep_until)?;
        self.retained.iter().try_for_each(|held| writeln!(out, "  {} at {}", held.database, held.location))
    }
}

impl fmt::Display for Forgotten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Removed former data of restore {} in {}", self.id, self.environment)?;
        self.removed.iter().try_for_each(|held| writeln!(out, "  {} at {}", held.database, held.location))
    }
}
