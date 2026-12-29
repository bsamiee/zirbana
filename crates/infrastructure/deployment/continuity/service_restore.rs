use core::{fmt, iter, num::NonZero};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Seek,
};

use futures::future::{join, join3};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, process_results};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Archive, Repository};
use zirbana_docker::DockerError;
use zirbana_docker::containers::{id_of, labels};
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{ArchiveReader, DatabaseCopy, Identity, archived_database};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_valkey::container::Engine;

use super::replacement::{Paused, Runtime, Writers, pause_writers, resume, runtime};
use super::{Archives, DataRestoration, Database, Source, data, databases, key_value, lost_machine, replacement};
use crate::disclosure::Withheld;
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::plan::placement;
use crate::requests::backups::ArchiveId;
use crate::requests::{Phase, Progress};
use crate::rollout::{self, Applied};
use crate::services::ServiceTarget;
use crate::services::postgres::queues::session;
use crate::state::{Claim, Snapshot};
use crate::volumes::directories::Directory;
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
    pub scope: RestoreScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreScope {
    Database,
    AllDatabases,
    MachineRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoring {
    pub database: Database,
    pub machine: Name,
    pub resources: BTreeSet<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Uuid>,
    pub archive: Archive,
    pub difference: Difference,
    pub target: Target,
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
    KeyValue { engine: Engine, container: String, volume: Box<record::Retained> },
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

#[derive(Serialize, Deserialize)]
pub(crate) struct Recovery {
    staging: Vec<Option<u32>> = Vec::new(),
    prepared: BTreeMap<usize, Prepared> = BTreeMap::new(),
    paused: BTreeMap<Name, Paused> = BTreeMap::new(),
    stage: Stage = Stage::Preparing,
    reservation: Uuid,
    owners: BTreeSet<Address> = BTreeSet::new(),
}

impl Recovery {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let paused = crate::state::renames::remap(self.paused, |machine, held| Ok((renames.name::<{ Kind::Machine }>(machine), held.renamed(renames))))?;
        Ok(Self { paused, owners: self.owners.renamed(renames), ..self })
    }

    fn excluded(&self, state: &Snapshot, placement: &Intent) -> Result<BTreeSet<Address>, DeploymentError> {
        let waiting = replacement::writers(state, &placement.dependencies)?;
        Ok(waiting.into_keys().chain(self.owners.iter().cloned()).collect())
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

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    Preparing,
    Pausing,
    Sealing,
    Switching,
    Resuming,
    Aborting { reopen: bool },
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
            Target::KeyValue { engine: reviewed, volume, .. } if expected.is_none_or(|expected| id == expected) && engine == Some(*reviewed) && mounted == **volume => Ok(id),
            _ => Err(refused(&entry.database, "the container, engine or data volume changed after review")),
        }
    }

    async fn review(&self, entry: &Restoring, repository: &Repository, reserved: Option<&Archive>, stage: Stage) -> Result<(), DeploymentError> {
        let archive = &entry.archive;
        (archive.subject == entry.database.subject() && reserved.is_none_or(|held| held.same_capture(archive) && held.version == archive.version))
            .ok_or_else(|| refused(&entry.database, "its archive selection changed after review"))?;
        if matches!(stage, Stage::Switching) {
            return Ok(());
        }
        repository.reviewed(archive).await?;
        let target = self.service(entry)?;
        match &entry.target {
            Target::Postgres { .. } => entry.require_postgres(&target.postgres()?.database_copies(&[&entry.database.name]).await?, stage),
            Target::KeyValue { container, .. } => self.key_value(entry, target, Some(container)).await.map(drop),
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

impl RestoreScope {
    fn select(
        instances: &[Instance<impl ServicePlacement>],
        state: &Snapshot,
        pins: &lost_machine::Pins,
        selected: Option<&Database>,
    ) -> Result<(Self, BTreeMap<Database, BTreeSet<Address>>), DeploymentError> {
        let scope = match selected {
            Some(_) => Self::Database,
            None if pins.databases.is_empty() && pins.resources.is_empty() => Self::AllDatabases,
            None => Self::MachineRecovery,
        };
        let wanted = |database: &Database| match scope {
            Self::Database => selected == Some(database),
            Self::AllDatabases => true,
            Self::MachineRecovery => pins.databases.contains_key(database),
        };
        let shares = instances.iter().flat_map(|instance| {
            databases(iter::once(instance)).filter(|(database, share)| !share.is_read() && wanted(database)).map(move |(database, share)| {
                let ownership = state.services.stored(&database.instance)?.ownership()?;
                let volume = instance.volume.as_ref().map_or_else(|| instance.address(), Address::from);
                (instance.placed.engine() == Some(ownership.engine)
                    && instance.category == ownership.category
                    && instance.address() == state.services.address(&database.instance)
                    && state.service_volume(&database.instance).is_some_and(|(point, _)| point.replica.owner == volume)
                    && ownership.shares.get(share.object()) == Some(&share.owner))
                .ok_or_else(|| refused(&database, "its deployed engine, volume or writable owner differs from the declaration"))?;
                Ok::<_, DeploymentError>((database, [share.owner.clone()]))
            })
        });
        let groups = process_results(shares, |shares| zirbana::errors::grouped::<_, _, BTreeSet<_>>(shares))?;
        pins.databases
            .iter()
            .filter(|(database, _)| wanted(database))
            .try_for_each(|(database, (_, pin))| (groups.get(database) == Some(&pin.owners)).ok_or_else(|| refused(database, "its lost database ownership changed")))?;
        let affected = groups.into_iter().map(|(database, declared)| {
            let ownership = state.services.stored(&database.instance)?.ownership()?;
            let owners = match ownership.engine {
                ServiceEngine::Valkey | ServiceEngine::Redis => ownership.shares.values().cloned().collect(),
                _ => declared,
            };
            Ok::<_, DeploymentError>((database, owners))
        });
        Ok((scope, affected.collect::<Result<_, _>>()?))
    }
}

pub(crate) async fn plan(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    selection: Option<(Database, ArchiveId)>,
    keep_until: Option<Timestamp>,
) -> Result<Restoration, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let (operator, state) = (&archives.operator, archives.operator.state().await?);
        lost_machine::ready(&state, archives.named)?;
        match pending(&state)? {
            Some((mut plan, recovery)) => {
                plan.matches(selection.as_ref()).ok_or_else(|| plan.unfinished())?;
                if matches!(recovery.stage, Stage::Switching) {
                    Box::pin(data::reconsider(run, &archives, &state, &mut plan.resources, keep_until)).await?;
                }
                return Ok(plan);
            }
            None => data::ensure_idle(&state)?,
        }
        let keep_until = keep_until
            .or_else(|| archives.policy.schedule.map(|policy| super::lock_end(policy.keep)))
            .filter(|until| *until > Timestamp::now())
            .ok_or_else(|| refused(environment, "state a future time with --keep-until, or declare a backup schedule with keep"))?;
        let instances = placement(document, archives.named, &state.native())?.resources.instances;
        let pins = lost_machine::pins(&state)?;
        let (selected, archive) = selection.as_ref().map_or((None, &ArchiveId::Latest), |(database, archive)| (Some(database), archive));
        let (scope, groups) = RestoreScope::select(&instances, &state, &pins, selected)?;
        let resources = match scope {
            RestoreScope::MachineRecovery => data::lost_plans(run, &archives, &state, keep_until, &pins.resources).await?,
            RestoreScope::Database | RestoreScope::AllDatabases => Vec::new(),
        };
        (!(groups.is_empty() && resources.is_empty())).ok_or_else(|| refused(environment, "choose a deployed database or key-value store. Adopt an existing database before replacing it"))?;
        let repository = archives.repository().await?;
        let reading = stream::iter(groups).map(async |(database, owners)| {
            let machine = operator.machine_of(&database.instance, &state)?.ok_or_else(|| database.unmanaged())?.clone();
            let docker = operator.docker(Some(&machine), &state).await?;
            let held = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: run.parallel };
            let (recovery, pin) = pins.databases.get(&database).map(|(request, pin)| (*request, pin)).unzip();
            let retained = pin.filter(|point| archive.matches(point.archive.id, point.archive.version.as_deref()));
            let archive = match retained {
                Some(point) => repository.reviewed(&point.archive).await?,
                None => archive.find(repository, database.subject(), || DeploymentError::NoArchive(database.clone())).await?,
            };
            let (source, file) = open(repository, &archive, &database, held).await?;
            let (target, difference) = changes(&state, held, &database, source, file).await?;
            Ok::<_, DeploymentError>(Restoring { database, machine, resources: owners, recovery, archive, difference, target })
        });
        let restores = reading.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration { id: Uuid::now_v7(), environment: environment.clone(), backend: document.backend.clone(), store: archives.store.clone().into(), keep_until, restores, resources, scope })
    })
    .await
}

impl Restoration {
    fn entry(&self, index: usize) -> Result<&Restoring, DeploymentError> { self.restores.get(index).ok_or_else(|| refused(self.id, format_args!("has no restoration for recorded entry {index}"))) }

    fn affected(&self) -> BTreeSet<Address> { self.restores.iter().flat_map(|entry| &entry.resources).chain(self.resources.iter().map(DataRestoration::owner)).cloned().collect() }

    fn machines(&self) -> BTreeSet<Name> { self.restores.iter().map(|entry| &entry.machine).chain(self.resources.iter().map(DataRestoration::machine)).cloned().collect() }

    fn archives(&self) -> impl Iterator<Item = &Archive> { self.restores.iter().map(|entry| &entry.archive).chain(self.resources.iter().map(|resource| &resource.archive)) }

    fn matches(&self, selection: Option<&(Database, ArchiveId)>) -> bool {
        match (selection, self.scope, self.restores.as_slice()) {
            (Some((database, archive)), RestoreScope::Database, [entry]) => entry.database == *database && archive.matches(entry.archive.id, entry.archive.version.as_deref()),
            (None, RestoreScope::MachineRecovery | RestoreScope::AllDatabases, _) => true,
            _ => false,
        }
    }

    fn marker(&self, entry: &Restoring) -> String { format!("{} {} {}", self.id, entry.archive.id, entry.archive.sha256) }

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
    let active = state.records.iter().find_map(|(address, record)| match address.segments() {
        [Segment::Backup, Segment::Snapshot(_)] => record.open(),
        _ => None,
    });
    active
        .map(|open| {
            let receipt = open.receipt.as_ref().ok_or(DeploymentError::Unresolved("restore progress"))?;
            Ok((serde_path_to_error::deserialize(&open.work)?, serde_path_to_error::deserialize(receipt)?))
        })
        .transpose()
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
        plan.restores.iter().any(|entry| entry.database == *database && entry.archive.id == id && (entry.archive.version.is_none() || version.is_none() || entry.archive.version.as_deref() == version))
    }))
}

pub(super) fn resources(state: &Snapshot) -> Result<Vec<DataRestoration>, DeploymentError> { Ok(pending(state)?.map_or_default(|(plan, _)| plan.resources)) }

pub(crate) fn affected(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    Ok(pending(state)?.map_or_default(|(plan, recovery)| plan.affected().into_iter().chain(recovery.owners).collect()))
}

pub(super) fn reservation(state: &Snapshot) -> Result<Option<Uuid>, DeploymentError> { Ok(pending(state)?.map(|(_, recovery)| recovery.reservation)) }

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> { pending(state)?.map_or(Ok(()), |(plan, _)| Err(plan.unfinished())) }

async fn open(repository: &Repository, archive: &Archive, database: &Database, target: ServiceTarget<'_>) -> Result<(Source, File), DeploymentError> {
    let source: Source = archive.read_description()?;
    (archive.subject == database.subject() && source.matches(database, target.stored.ownership()?.engine)).ok_or_else(|| refused(database, "the archive belongs to a different engine or database"))?;
    Ok((source, repository.download(archive).await?))
}

impl Restoring {
    fn require_postgres(&self, copies: &BTreeMap<String, DatabaseCopy>, stage: Stage) -> Result<(), DeploymentError> {
        let current = copies.get(&self.database.name);
        matches!((&self.target, current), (Target::Postgres { system, oid, limit }, Some(copy))
            if copy.identity == (Identity { system: *system, oid: *oid }) && (copy.limit == *limit || matches!(stage, Stage::Sealing) && copy.limit == 0))
        .ok_or_else(|| refused(&self.database, "its cluster, database or connection limit changed after review"))
    }
}

async fn changes(state: &Snapshot, target: ServiceTarget<'_>, database: &Database, source: Source, file: File) -> Result<(Target, Difference), DeploymentError> {
    match source {
        Source::Postgres(snapshot) => {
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
        Source::Valkey(dataset) => {
            let (container, volume) = key_value_volume(state, target, database).await?;
            let image = target.docker.image_of(&container).await?;
            let namespace = NAMESPACE;
            let measuring = dataset.engine.sample(target.docker, &container);
            let loading = dataset.rehearse(target.docker, &namespace, image.id.as_ref(), file.into());
            let (current, archived) = tokio::join!(measuring, loading);
            let (current, archived_keys) = both(current.map_err(DeploymentError::from), archived.map_err(DeploymentError::from))?;
            let current_keys = current.databases.values().filter_map(|stats| stats.get("keys")).sum();
            Ok((Target::KeyValue { engine: dataset.engine, container, volume: Box::new(volume) }, Difference::KeyValue { current_keys, archived_keys }))
        }
    }
}

async fn key_value_volume(state: &Snapshot, target: ServiceTarget<'_>, database: &Database) -> Result<(String, record::Retained), DeploymentError> {
    let (point, volume) = state.service_volume(&database.instance).ok_or_else(|| database.unmanaged())?;
    let directory = Directory::on_host(state, target.project, target.docker, &point.replica.owner, volume).await?;
    let name = target.container();
    let (current, mounted) = join(target.docker.container(&name), target.docker.volume(&volume.volume)).await;
    let (current, mounted) = both(current.map_err(DeploymentError::from), mounted.map_err(DeploymentError::from))?;
    let current = current.ok_or(DockerError::Missing { subject: name })?;
    let mounted = mounted.ok_or_else(|| refused(database, "its durable data volume is unavailable"))?;
    volume.refusal(point, Some(&mounted)).map_or(Ok(()), |reason| Err(refused(database, reason)))?;
    let data = current.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some(zirbana_valkey::container::DATA));
    let labels = labels(&current);
    let engine = target.stored.ownership()?.engine;
    (target.project.owns(labels)
        && labelled(labels, WorkloadLabel::ServiceEngine) == Some(<&str>::from(engine))
        && volume.matches(point, target.project, &mounted, directory.as_deref())
        && data.and_then(|mount| mount.name.as_ref()) == Some(&volume.volume))
    .ok_or_else(|| refused(database, "its container does not mount the recorded data volume"))?;
    Ok((id_of(&current)?.to_owned(), record::Retained { created: record::created(&mounted), ..volume.clone() }))
}

// --- [CUTOVER]

impl Restoration {
    fn require_placement(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        self.restores.iter().try_for_each(|entry| (state.home(&entry.database.instance) == Some(&entry.machine)).ok_or_else(|| refused(&entry.database, "its placement changed after review")))
    }

    async fn review_databases(&self, instances: &[Instance<impl ServicePlacement>], cutover: &Cutover<'_>, repository: &Repository, stage: Stage) -> Result<(), DeploymentError> {
        let pins = lost_machine::pins(cutover.state)?;
        let changed = || refused(&self.environment, "the databases or machine recovery selections changed after review");
        let selected = match (self.scope, self.restores.as_slice(), self.resources.as_slice()) {
            (RestoreScope::Database, [entry], []) => Some(&entry.database),
            (RestoreScope::AllDatabases, [_, ..], []) => None,
            (RestoreScope::MachineRecovery, _, resources) if pins.resources.keys().eq(resources.iter().map(DataRestoration::owner).sorted_unstable()) => None,
            _ => return Err(changed()),
        };
        let (scope, groups) = RestoreScope::select(instances, cutover.state, &pins, selected)?;
        (scope == self.scope && groups.keys().eq(self.restores.iter().map(|entry| &entry.database))).ok_or_else(changed)?;
        let reviewing = stream::iter(self.restores.iter().zip(groups)).map(async |(entry, (database, owners))| {
            let (recovery, pin) = pins.databases.get(&database).map(|(request, pin)| (*request, pin)).unzip();
            (entry.recovery == recovery).ok_or_else(changed)?;
            (entry.resources == owners).ok_or_else(|| refused(&database, "its ownership changed after review"))?;
            let reserved = pin.map(|pin| &pin.archive).filter(|held| self.scope == RestoreScope::MachineRecovery || entry.archive.id == held.id && entry.archive.version == held.version);
            cutover.review(entry, repository, reserved, stage).await
        });
        reviewing.buffered(cutover.bound.get()).try_collect().await
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let archives = Archives::open(run, document, &self.environment, host).await?;
        (self.backend == document.backend && self.store == archives.store.clone().into()).ok_or_else(|| refused(&self.environment, "the backend or archive store changed after review"))?;
        let (operator, id) = (&archives.operator, self.id);
        operator
            .reviewed(run, zirbana_state::Scope::everything(), format_args!("backup restore {} {id}", archives.named.id.name()), async |review| {
                let state = review.state();
                lost_machine::ready(&state, archives.named)?;
                let address = self.address()?;
                let result = |restoration: Self, applied, verified| {
                    let retained = restoration.retained();
                    Restored { restoration, retained, verified, applied }
                };
                match state.record(&address) {
                    Some(held) if held.removed().is_some() => return Err(refused(self.id, "its former data was already retired")),
                    Some(held) if let Some(done) = &held.standing => {
                        let verified = state.output(&address, "verified")?.unwrap_or_default();
                        return (done.work == serde_json::to_value(&self)?).then(|| result(self, None, verified)).ok_or_else(|| refused(id, "a different restore already completed under this ID"));
                    }
                    _ => (),
                }
                crate::rotation::ensure_idle(&state, &self.environment)?;
                let placement = placement(document, archives.named, &state.native())?;
                let affected = self.affected();
                let writers = Writers::for_data(&state, &placement.dependencies, &affected, self.machines());
                let (mut recovery, resumed) = self.progress(&state, &writers)?;
                self.require_placement(&state)?;
                let claim = review.claim;
                let runtime = run.bounded(async || runtime(operator, &state, claim, run.parallel, &writers.machines).await).await?;
                let cutover = Cutover { operator, state: &state, claim, runtime: &runtime, bound: run.parallel };
                let repository = run.bounded(async || archives.repository().await).await?;
                let eligibility = match recovery.stage {
                    Stage::Aborting { .. } | Stage::Resuming => Ok(()),
                    phase =>
                        run.bounded(async || {
                            writers.containers(&runtime, operator, run.parallel).await?;
                            self.review_databases(&placement.resources.instances, &cutover, repository, phase).await?;
                            match self.resources.as_slice() {
                                [] => Ok(()),
                                resources => Box::pin(data::review(run, &archives, &state, resources)).await,
                            }
                        })
                        .await,
                };
                match (resumed, recovery.stage, eligibility) {
                    (_, _, Err(error @ DeploymentError::Ended { .. })) => return Err(error),
                    (true, Stage::Preparing | Stage::Pausing | Stage::Sealing, Err(error)) => {
                        review.accept().await?;
                        let cleanup = self.abort(&cutover, &mut recovery, repository, &placement, &error).await;
                        return DeploymentError::cleaned(Err(error), cleanup);
                    }
                    (_, _, eligibility) => eligibility?,
                }
                review.accept().await?;
                if !resumed {
                    let work = serde_json::to_value(&self)?;
                    let receipt = serde_json::to_value(&recovery)?;
                    let reserving = async || super::reserve(self.archives(), claim, repository, recovery.reservation, run.parallel).await;
                    if let Err(error) = run.bounded(reserving).await {
                        return DeploymentError::cleaned(Err(error), super::release(self.archives(), claim, repository, recovery.reservation, run.parallel).await);
                    }
                    claim.record(&address, |held| held.intend(&address, Action::Run, work, receipt, None)).await??;
                }
                run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed } });
                Box::pin(self.execute(run, &archives, &cutover, &writers, &mut recovery, &placement)).await?;
                let applied = Box::pin(self.finish(run, &placement, &cutover, &recovery, repository)).await?;
                let verified = recovery.prepared.into_iter().map(|(index, copy)| Ok((self.entry(index)?.database.to_string(), copy.verified))).collect::<Result<_, DeploymentError>>()?;
                let result = result(self, applied, verified);
                if result.complete() {
                    let outputs = Outputs::default().with("retained", &result.retained)?.with("verified", &result.verified)?;
                    claim.record(&address, |held| held.complete(outputs)).await?;
                    run.progressed(Progress::Change { address, phase: Phase::Completed });
                }
                Ok(result)
            })
            .await
    }

    fn progress(&self, state: &Snapshot, writers: &Writers) -> Result<(Recovery, bool), DeploymentError> {
        let pending = pending(state)?;
        let resumed = pending.is_some();
        let mut recovery = match pending {
            Some((prior, recovery)) if self == &prior => recovery,
            Some((prior, recovery)) if prior.id == self.id && matches!(recovery.stage, Stage::Switching) && data::revises(&self.resources, &prior.resources) => {
                (self == &Self { resources: self.resources.clone(), ..prior }).ok_or_else(|| self.unfinished())?;
                recovery
            }
            Some((prior, _)) => return Err(prior.unfinished()),
            None => {
                data::ensure_idle(state)?;
                (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
                Recovery { reservation: Uuid::new_v4(), .. }
            }
        };
        if self.scope == RestoreScope::MachineRecovery || self.restores.iter().any(|entry| entry.recovery.is_some()) {
            let daemons = writers.machines.iter().map(|machine| Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons));
            recovery.owners.extend(writers.owners.iter().cloned().chain(daemons));
        }
        Ok((recovery, resumed))
    }

    async fn record(&self, claim: &Claim, recovery: &mut Recovery, stage: Stage) -> Result<(), DeploymentError> {
        recovery.stage = stage;
        let receipt = serde_json::to_value(&*recovery)?;
        claim
            .record(&self.address()?, |held| {
                let open = held.latest.as_mut().filter(|held| held.outcome.is_none()).ok_or(DeploymentError::Unresolved("restore"))?;
                open.receipt = Some(receipt);
                Ok(())
            })
            .await?
    }

    async fn execute(&self, run: &Run, archives: &Archives<'_>, cutover: &Cutover<'_>, writers: &Writers, recovery: &mut Recovery, placement: &Intent) -> Result<(), DeploymentError> {
        let claim = cutover.claim;
        let repository = archives.repository().await?;
        let resumed = matches!(recovery.stage, Stage::Switching);
        let prepared = match recovery.stage {
            Stage::Resuming => return Ok(()),
            Stage::Aborting { .. } => Err(refused(self.id, "resuming cleanup of the refused restore")),
            stage =>
                run.bounded(async || {
                    let pausing = match stage {
                        Stage::Preparing => {
                            for (index, entry) in self.restores.iter().enumerate() {
                                let target = cutover.service(entry)?;
                                let (source, file) = open(repository, &repository.reviewed(&entry.archive).await?, &entry.database, target).await?;
                                claim.admit().await?;
                                self.stage(index, Data { entry, target, source, file }, cutover, recovery).await?;
                            }
                            Stage::Pausing
                        }
                        phase => phase,
                    };
                    if !resumed {
                        (self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
                        self.admit_exchanges(cutover, recovery).await?;
                    }
                    let active = writers.participants(cutover.runtime, cutover.operator, cutover.state, run.parallel).await?;
                    active.into_iter().for_each(|(machine, active)| recovery.paused.entry(machine).or_default().extend(active));
                    self.record(claim, recovery, pausing).await?;
                    pause_writers(cutover.runtime, &recovery.paused, claim).await?;
                    if matches!(pausing, Stage::Pausing) {
                        self.record(claim, recovery, Stage::Sealing).await?;
                    }
                    self.connections(cutover, recovery).await?;
                    self.receipts(cutover, &recovery.prepared, placement).await
                })
                .await,
        };
        match prepared {
            Err(error @ DeploymentError::Ended { .. }) => return Err(error),
            Err(error) if !resumed => {
                let cleanup = self.abort(cutover, recovery, repository, placement, &error).await;
                return DeploymentError::cleaned(Err(error), cleanup);
            }
            result => result?,
        }
        if !resumed {
            self.record(claim, recovery, Stage::Switching).await?;
        }
        let parent = self.address()?;
        let started = |address: Address| {
            run.progressed(Progress::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed } });
            address
        };
        let exchanges = stream::iter(self.restores.iter().enumerate()).then(async |(index, entry)| {
            let address = started(entry.resources.first().cloned().unwrap_or_else(|| cutover.state.services.address(&entry.database.instance)));
            run.bounded(async || {
                claim.admit().await?;
                self.exchange(index, entry, cutover, recovery.prepared.get(&index)).await
            })
            .await?;
            Ok::<_, DeploymentError>(address)
        });
        let transfers = stream::iter(&self.resources).then(async |resource| {
            let address = started(resource.owner().clone());
            Box::pin(resource.restore_in_claim(run, archives, &claim.state(), data::Execution::Integrated { claim, parent: &parent })).await?;
            Ok(address)
        });
        exchanges.chain(transfers).map_ok(|address| run.progressed(Progress::Change { address, phase: Phase::Completed })).try_collect::<()>().await?;
        self.record(claim, recovery, Stage::Resuming).await
    }

    async fn abort(&self, cutover: &Cutover<'_>, recovery: &mut Recovery, repository: &Repository, placement: &Intent, error: &DeploymentError) -> Result<(), DeploymentError> {
        let claim = cutover.claim;
        let reopen = matches!(recovery.stage, Stage::Sealing | Stage::Aborting { reopen: true });
        self.record(claim, recovery, Stage::Aborting { reopen }).await?;
        let restarting = async {
            self.connections(cutover, recovery).await?;
            let blocked = recovery.excluded(cutover.state, placement)?;
            resume(cutover.runtime, &recovery.paused, &blocked, claim).await
        };
        let releasing = super::release(self.archives(), claim, repository, recovery.reservation, cutover.bound);
        let outcomes: [_; 3] = join3(restarting, self.abandon(cutover, recovery), releasing).await.into();
        DeploymentError::all(outcomes.into_iter().filter_map(Result::err))?;
        claim.record(&self.address()?, |held| held.reject(error.to_string())).await?;
        Ok(())
    }

    async fn finish(&self, run: &Run, placement: &Intent, cutover: &Cutover<'_>, recovery: &Recovery, repository: &Repository) -> Result<Option<Applied>, DeploymentError> {
        let (operator, claim) = (cutover.operator, cutover.claim);
        let restored = self.restores.iter().map(|entry| entry.database.clone()).collect();
        let resources = self.resources.iter().map(|resource| resource.owner().clone()).collect();
        run.bounded(async || {
            self.connections(cutover, recovery).await?;
            super::release(self.archives(), claim, repository, recovery.reservation, run.parallel).await?;
            lost_machine::recovered(claim, repository, &restored, &resources).await
        })
        .await?;
        let excluded = recovery.excluded(&claim.state(), placement)?;
        let applied = Box::pin(rollout::recover(run, operator.document, &self.environment, operator.host, claim, &recovery.owners)).await;
        DeploymentError::cleaned(applied, run.bounded(async || resume(cutover.runtime, &recovery.paused, &excluded, claim).await).await)
    }

    async fn stage(&self, index: usize, Data { entry, target, source, mut file }: Data<'_>, cutover: &Cutover<'_>, recovery: &mut Recovery) -> Result<(), DeploymentError> {
        let claim = cutover.claim;
        match (&entry.target, source, &entry.difference) {
            (Target::Postgres { system, .. }, Source::Postgres(_), Difference::Postgres { .. }) => {
                let server = target.postgres()?;
                let candidate = candidate(self.id, index);
                let copies = server.database_copies(&[&candidate, &entry.database.name]).await?;
                entry.require_postgres(&copies, recovery.stage)?;
                let marker = self.marker(entry);
                let staging = recovery.staging.get(index).copied().flatten().map(|oid| Identity { system: *system, oid });
                let (identity, verified) = match (copies.get(&candidate), recovery.prepared.get(&index)) {
                    (Some(copy), known) if Some(copy.identity) == staging && copy.limit == 0 && copy.comment.as_deref() == Some(marker.as_str()) => match known {
                        Some(known) if known.oid == copy.identity.oid => return Ok(()),
                        None => (copy.identity, None),
                        Some(_) => return Err(refused(&entry.database, "its staged database identity changed")),
                    },
                    (None, None) => {
                        let identity = match staging {
                            Some(identity) => identity,
                            None => {
                                let identity = server.recovery_identity(*system).await?;
                                recovery.staging.push(Some(identity.oid));
                                self.record(claim, recovery, Stage::Preparing).await?;
                                identity
                            }
                        };
                        claim.admit().await?;
                        let verified = Box::pin(server.stage_recovery(tokio::fs::File::from_std(file.try_clone()?), &candidate, &marker, identity)).await?;
                        (identity, Some(verified))
                    }
                    _ => return Err(refused(&entry.database, "its recovered database changed during preparation")),
                };
                let prepared = Self::prepared(target, &candidate, file, identity, &marker, verified).await?;
                recovery.prepared.insert(index, prepared);
                self.record(claim, recovery, Stage::Preparing).await
            }
            (Target::KeyValue { engine, container, .. }, Source::Valkey(dataset), Difference::KeyValue { .. }) if *engine == dataset.engine => {
                let image = target.docker.image_of(container).await?;
                dataset.rehearse(target.docker, &NAMESPACE, image.id.as_ref(), file.try_clone()?.into()).await?;
                cutover.key_value(entry, target, Some(container)).await?;
                if recovery.staging.len() == index {
                    recovery.staging.push(None);
                    self.record(claim, recovery, Stage::Preparing).await?;
                }
                file.rewind()?;
                dataset.engine.stage_restore(target.docker, &NAMESPACE, container, &self.id.to_string(), file.into()).await?;
                Ok(())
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
        let relay = session(&server, candidate, Some(identity.system), async |connection| schema.relay_progress(connection).await).await?;
        Ok(Prepared { oid, comment: archive.comment().map(str::to_owned), relay, verified })
    }

    async fn admit_exchanges(&self, cutover: &Cutover<'_>, recovery: &Recovery) -> Result<(), DeploymentError> {
        let allowing = stream::iter(self.restores.iter().enumerate()).map(async |(index, entry)| {
            let target = cutover.service(entry)?;
            match &entry.target {
                Target::KeyValue { container, .. } => cutover.key_value(entry, target, Some(container)).await.map(drop),
                Target::Postgres { .. } => {
                    let (candidate, former) = (candidate(self.id, index), self.location(index, entry));
                    let server = target.postgres()?;
                    let copies = server.database_copies(&[&candidate, &entry.database.name]).await?;
                    entry.require_postgres(&copies, recovery.stage)?;
                    let staged = recovery.prepared.get(&index).zip(copies.get(&candidate));
                    staged
                        .filter(|(known, copy)| copy.identity.oid == known.oid && copy.limit == 0 && copy.comment.as_ref() == Some(&self.marker(entry)))
                        .ok_or_else(|| refused(&entry.database, "its recovered database changed during preparation"))?;
                    Ok(server.admit_exchange(&candidate, &entry.database.name, &former).await?)
                }
            }
        });
        allowing.buffered(cutover.bound.get()).try_collect().await
    }

    async fn connections(&self, cutover: &Cutover<'_>, recovery: &Recovery) -> Result<(), DeploymentError> {
        if matches!(recovery.stage, Stage::Aborting { reopen: false }) {
            return Ok(());
        }
        let connecting = stream::iter(&recovery.prepared).then(async |(&index, prepared)| {
            let entry = self.entry(index)?;
            let Target::Postgres { system, oid, limit } = entry.target else { return Err(refused(&entry.database, "has no PostgreSQL restoration")) };
            let target = cutover.service(entry)?;
            let server = target.postgres()?;
            let database = &entry.database.name;
            let held = server.database_copies(&[database]).await?;
            let changed = || refused(&entry.database, "its cluster or database changed during the restore");
            let current = held.get(database).filter(|copy| copy.identity.system == system).ok_or_else(changed)?;
            let observed = current.identity.oid;
            let reopen = (current.limit != limit).then_some(limit);
            let desired = match recovery.stage {
                Stage::Sealing if observed == oid => Some(0),
                Stage::Switching if [oid, prepared.oid].contains(&observed) => Some(0),
                Stage::Resuming if observed == prepared.oid => reopen,
                Stage::Aborting { reopen: true } if observed == oid => reopen,
                _ => return Err(changed()),
            };
            [0, limit].contains(&current.limit).ok_or_else(|| refused(&entry.database, "its connection limit changed during the restore"))?;
            let Some(desired) = desired else { return Ok(()) };
            cutover.claim.admit().await?;
            Ok::<_, DeploymentError>(server.restore_connections(database, current.identity, desired).await?)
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
                let marker = self.marker(entry);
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
    async fn receipts(&self, cutover: &Cutover<'_>, prepared: &BTreeMap<usize, Prepared>, placement: &Intent) -> Result<(), DeploymentError> {
        if prepared.is_empty() {
            return Ok(());
        }
        let (operator, state, runtime, bound) = (cutover.operator, cutover.state, cutover.runtime, cutover.bound);
        let selected = prepared
            .iter()
            .map(|(&index, copy)| {
                let entry = self.entry(index)?;
                let Target::Postgres { system, .. } = entry.target else { return Err(refused(&entry.database, "has no PostgreSQL restoration")) };
                Ok((&entry.database, (system, &copy.relay)))
            })
            .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let declared = databases(&placement.resources.instances).filter_map(|(database, share)| matches!(share.kind, ShareKind::Database { .. }).then_some(database));
        let historical = state
            .services
            .instances
            .iter()
            .filter_map(|(name, instance)| {
                let held = instance.ownership.as_ref()?;
                (held.engine == ServiceEngine::Postgres).then_some((name, held))
            })
            .flat_map(|(instance, held)| held.shares.keys().map(|name| Database { instance: instance.clone(), name: name.clone() }));
        let postgres = declared.chain(historical).collect::<BTreeSet<_>>();
        let reading = stream::iter(postgres).map(async |database| {
            let machine = state.home(&database.instance).ok_or_else(|| database.unmanaged())?;
            let docker = &runtime.get(machine).ok_or_else(|| refused(machine, "cannot read relay receipts"))?.docker;
            let target = ServiceTarget { docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound };
            let schema = Schema::default();
            let (expected, proposed) = selected.get(&database).copied().unzip();
            let server = target.postgres()?;
            let current = session(&server, &database.name, expected, async |connection| schema.relay_progress(connection).await).await?;
            proposed.is_none_or(|copy| !copy.behind(&current)).ok_or_else(|| refused(&database, "the archive predates live relay receipts or pruned outbox messages"))?;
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
                    let marker = self.marker(entry);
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
        DeploymentError::all(dropping.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }
}

// --- [RETENTION]

pub(crate) fn retaining(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    ensure_idle(state)?;
    data::ensure_idle(state)?;
    let now = Timestamp::now();
    let plans = state.records.iter().filter_map(|(address, record)| {
        let [Segment::Backup, Segment::Snapshot(_)] = address.segments() else { return None };
        Some(serde_path_to_error::deserialize::<_, Restoration>(&record.standing.as_ref()?.work))
    });
    process_results(plans, |plans| {
        plans
            .filter(|plan| plan.keep_until > now)
            .flat_map(|plan| plan.restores)
            .flat_map(|entry| {
                let name = &entry.database.instance;
                let storage =
                    state.service_volume(name).into_iter().flat_map(|(point, volume)| iter::once(point.replica.owner.clone()).chain(volume.backing.iter().map(|mount| Address::from(&mount.disk))));
                iter::once(state.services.address(name)).chain(storage)
            })
            .collect()
    })
    .map_err(DeploymentError::from)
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
            writeln!(out, "{} on {} from {} at {}", entry.database, entry.machine, super::archive_id(entry.archive.id, entry.archive.version.as_deref()), entry.archive.captured)?;
            entry.resources.iter().try_for_each(|resource| writeln!(out, "  {resource}"))?;
            match &entry.difference {
                Difference::Postgres { source_system, reader, bytes, required_bytes, objects } => {
                    writeln!(out, "  Cluster {source_system}, {bytes} bytes. Requires {reader} and {required_bytes} free bytes including WAL")?;
                    objects.iter().try_for_each(|diff| writeln!(out, "  {} changes from {} to {}", diff.object, diff.current, diff.archive))
                }
                Difference::KeyValue { current_keys, archived_keys } => writeln!(out, "  {current_keys} live keys, {archived_keys} keys in the restored archive"),
            }
        })?;
        self.restores.first().map(|_| writeln!(out, "Former database contents stay until at least {}", self.keep_until)).transpose()?;
        self.resources.iter().try_for_each(|resource| write!(out, "{resource}"))
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restored {} in {}", self.restoration.id, self.restoration.environment)?;
        self.verified.iter().try_for_each(|(database, verified)| verified.changed.iter().try_for_each(|difference| writeln!(out, "  {database} {difference}")))?;
        self.retained.iter().try_for_each(|held| writeln!(out, "  {} keeps its former data at {} until at least {}", held.database, held.location, self.restoration.keep_until))?;
        self.restoration.resources.iter().try_for_each(|resource| resource.report(out))?;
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
