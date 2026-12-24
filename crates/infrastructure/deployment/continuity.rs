use core::fmt;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::time::Instant;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind};
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_docker::Docker;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_state::records::Revision;

use crate::accounts::{Accounts, Secrets};
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget};
use crate::machines::connections::Connections;
use crate::ownership::{checkout, project};
use crate::plan::Target;
use crate::remote::environment_store;
use crate::requests::ArchiveId;
use crate::services::ServiceTarget;
use crate::state::{Claim, local_services};
use crate::{DeploymentError, DriverError, inventory, remote};

pub(super) mod postgres;
pub mod schedule;

use self::postgres::Metadata;

// --- [VALUES] --------------------------------------------------------------------------

const FORMAT: ArchiveFormat = ArchiveFormat { content_type: "application/x-tar", metadata_name: "zirbana-postgresql-snapshot" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Database {
    #[arg(long, required = false, requires = "name")]
    pub instance: Name,
    #[arg(long = "database", required = false, requires = "instance")]
    pub name: String,
}

impl fmt::Display for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}.{}", self.instance, self.name) }
}

#[derive(Debug, Default, Serialize)]
pub struct Coverage {
    pub databases: BTreeSet<Database>,
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{resource} on {instance} ({reason})")]
pub struct Exclusion {
    pub resource: Address,
    pub instance: Name,
    pub reason: ExclusionReason,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum ExclusionReason {
    #[display("provider-hosted PostgreSQL")]
    HostedPostgres,
    #[display("durable key-value storage")]
    KeyValue,
    #[display("object storage")]
    ObjectStorage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub database: Database,
    pub id: Uuid,
    pub stored: Timestamp,
    pub bytes: u64,
}

impl fmt::Display for Archive {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}  {}  {}  {}", self.database, self.id, self.stored, bytesize::ByteSize(self.bytes)) }
}

#[derive(Debug, Serialize)]
pub struct Archives {
    pub archives: Vec<Archive>,
}

impl fmt::Display for Archives {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.archives.iter().try_for_each(|archive| writeln!(out, "{archive}")) }
}

#[derive(Debug, Serialize)]
pub struct Backups {
    pub archives: Vec<Archive>,
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, Serialize)]
pub struct Failure {
    pub database: Database,
    pub reason: String,
}

impl fmt::Display for Backups {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|archive| writeln!(formatter, "{archive}"))?;
        self.failures.iter().try_for_each(|failure| writeln!(formatter, "{}: {}", failure.database, failure.reason))?;
        self.excluded.iter().try_for_each(|share| writeln!(formatter, "Outside archive coverage, {share}"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("no retained archive for {0}")]
    NoArchive(Database),
    #[error("environment `{0}` has no backup destination")]
    NoBucket(Name),
    #[error("environment `{0}` has no host-managed PostgreSQL database to archive")]
    NoDatabases(Name),
    #[error("`{0}` is not a host-managed PostgreSQL database in this environment")]
    Database(Database),
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    #[error("PostgreSQL image `{0}` has no portable repository digest")]
    Image(String),
    #[error("one or more PostgreSQL backups failed\n{0}")]
    Independent(Backups),
}

impl Database {
    fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }
}

impl Archive {
    fn new(zirbana_backup::Archive { subject, id, stored, bytes }: zirbana_backup::Archive) -> Option<Self> {
        Some(Self { database: Database { instance: subject.service.parse().ok()?, name: subject.name }, id, stored, bytes })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub instance: Name,
    pub database: String,
    pub captured: Timestamp,
    pub source_system: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    pub restored: VerifiedRestore,
}

impl fmt::Display for Recovery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Restored `{}.{}` as captured on cluster {} at {}", self.instance, self.database, self.source_system, self.captured)?;
        if let Some(archive) = &self.archive {
            write!(formatter, " from archive {archive}")?;
        }
        formatter.write_str(" in an isolated PostgreSQL instance")?;
        if let Some(machine) = &self.machine {
            write!(formatter, " on {machine}")?;
        }
        writeln!(
            formatter,
            ". Inventory matched for {} relations, {} rows and {} large objects. PostgreSQL consistency checks passed.",
            self.restored.relations, self.restored.rows, self.restored.large_objects,
        )
    }
}

struct ArchiveSource<'source> {
    home: &'source Path,
    project: &'source zirbana_docker::Project,
    environment: &'source Environment,
    held: &'source Secrets,
    accounts: &'source Accounts,
    storage: &'source Repository<Metadata>,
    deadline: Option<Instant>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BACKUP]

pub async fn backup(run: &mut Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Backups, DeploymentError> {
    let deadline = run.deadline();
    let named = crate::plan::environment(document, environment)?;
    let (requested, held, native, store, storage) = run
        .bounded(async || {
            let instances = placement(document, named)?.resources.instances;
            let coverage = Coverage::of(&instances);
            let requested = match selected {
                Some(database) if coverage.databases.contains(database) => Coverage { databases: BTreeSet::from([database.clone()]), ..Coverage::default() },
                Some(database) => return Err(BackupError::Database(database.clone()).into()),
                None if coverage.databases.is_empty() => return Err(BackupError::NoDatabases(environment.clone()).into()),
                None => coverage,
            };
            let (held, native) = inputs(document, named, host).await;
            let accounts = Accounts::new(&held.names, native);
            let storage = storage(document, named, &accounts).await?;
            let store = environment_store(document, host, &held).await?;
            Ok::<_, DeploymentError>((requested, held, native, store, storage))
        })
        .await?;
    let holder = host.claimant(format_args!("backup create {environment}"));
    let claim = store.open(environment, &holder).await?;
    let result = run
        .bounded(async || {
            let accounts = Accounts::new(&held.names, native);
            let project = project(&document.backend, environment);
            let archive = ArchiveSource { home: &host.home, project: &project, environment: named, held: &held, accounts: &accounts, storage: &storage, deadline };
            Box::pin(saved(requested, &storage, named.backup.as_ref().and_then(|backups| backups.schedule), async |database| Box::pin(archive.save(database, &claim)).await)).await
        })
        .await;
    crate::host::released(claim, result).await
}

async fn saved(
    Coverage { databases, excluded }: Coverage,
    storage: &Repository<Metadata>,
    schedule: Option<BackupSchedule>,
    mut save: impl AsyncFnMut(&Database) -> Result<zirbana_backup::Archive, DeploymentError>,
) -> Result<Backups, DeploymentError> {
    let bound = processors()?;
    let mut report = Backups { archives: Vec::with_capacity(databases.len()), failures: Vec::new(), excluded };
    for database in databases {
        let failure = match save(&database).await {
            Ok(saved) => {
                let expired = futures::future::OptionFuture::from(schedule.map(|schedule| storage.retain(&saved.subject, schedule.keep, bound))).await.transpose();
                report.archives.extend(Archive::new(saved));
                expired.err().map(DeploymentError::from)
            }
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(source) => Some(source),
        };
        report.failures.extend(failure.map(|source| Failure { database, reason: std::error::Report::new(source).to_string() }));
    }
    match report.failures.as_slice() {
        [] => Ok(report),
        _ => Err(BackupError::Independent(report).into()),
    }
}

pub async fn backups(run: &mut Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Archives, DeploymentError> {
    run.bounded(async || {
        let named = crate::plan::environment(document, environment)?;
        let (held, native) = inputs(document, named, host).await;
        let accounts = Accounts::new(&held.names, native);
        let archives = storage(document, named, &accounts).await?.list(selected.map(Database::subject).as_ref()).await?;
        Ok(Archives { archives: archives.into_iter().filter_map(Archive::new).collect() })
    })
    .await
}

pub async fn verify(run: &mut Run, document: &Document, environment: &Name, host: &Host, database: &Database, archive: ArchiveId, machine: Option<&Name>) -> Result<Recovery, DeploymentError> {
    let deadline = run.deadline();
    run.bounded(async || {
        let named = crate::plan::environment(document, environment)?;
        let declared = machine.map(|name| named.machines.iter().find(|item| item.id.name() == name && item.uses_ssh()).ok_or_else(|| unreached(name))).transpose()?;
        let (held, native) = inputs(document, named, host).await;
        let accounts = Accounts::new(&held.names, native);
        let storage = storage(document, named, &accounts).await?;
        let subject = database.subject();
        let id = match archive {
            ArchiveId::Exact(id) => id,
            ArchiveId::Latest => storage.list(Some(&subject)).await?.first().map(|latest| latest.id).ok_or_else(|| BackupError::NoArchive(database.clone()))?,
        };
        let destination = match declared {
            None => itertools::Either::Left(guest::connect(EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?),
            Some(declared) => itertools::Either::Right(declared),
        };
        let file = NamedTempFile::new()?;
        let metadata = storage.open(&subject, id, file.reopen()?).await?;
        metadata.portable()?;
        let docker = match destination {
            itertools::Either::Left(docker) => docker,
            itertools::Either::Right(target) => {
                let name = target.id.name();
                let (mut machines, _) = remote::access(document, named, host, &held, &accounts, [target], processors()?).await?;
                let connection = machines.remove(name).ok_or_else(|| unreached(name))??.connected(name)?;
                Docker::connect(zirbana_docker::Host::from(&connection))?
            }
        };
        Box::pin(postgres::restore(&docker, database, &metadata, &file, deadline, host.registries(held.docker_auth_config.as_ref()))).await.map(|restored| Recovery {
            archive: Some(id),
            machine: machine.cloned(),
            ..restored
        })
    })
    .await
}

// --- [ARCHIVE_SOURCE]

impl ArchiveSource<'_> {
    async fn save(&self, database: &Database, claim: &Claim) -> Result<zirbana_backup::Archive, DeploymentError> {
        let subject = database.subject();
        let target = OperationTarget::Backup { instance: database.instance.clone(), database: database.name.clone() };
        let pending = claim.state().journal().unsettled_for(&target, OperationAction::Backup).map(|(id, operation)| (id.clone(), operation.request()));
        let operation = pending.as_ref().map_or_else(|| OperationId { revision: Revision::new(Timestamp::now()), target, action: OperationAction::Backup }, |(id, _)| id.clone());
        let ready = futures::future::OptionFuture::from(pending.as_ref().map(|(_, id)| self.storage.find(&subject, *id))).await.transpose()?.flatten();
        let archive = match ready {
            Some(archive) => archive,
            None => {
                let machine = claim.state().contents.volumes.get(&database.instance).ok_or_else(|| unrecorded(database))?.clone();
                let owner = Id::<{ Kind::Machine }>::try_from(machine.clone()).map_err(io::Error::other)?;
                let declared = self.environment.machines.iter().find(|item| item.id.name() == &machine).ok_or_else(|| unreached(&machine))?;
                claim.state().contents.record.stored(&database.instance)?;
                let existing = match pending {
                    Some((_, id)) => {
                        claim.intend(&operation, Timestamp::now(), Some(owner.clone())).await?;
                        Some(id)
                    }
                    None => None,
                };
                let connections = Connections::new(self.home, self.project, self.environment, self.accounts, &self.held.names);
                let connection = remote::server::observe(&connections, declared, &claim.state()).await?.connected(&machine)?;
                let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
                let state = claim.state();
                let stored = state.contents.record.stored(&database.instance)?;
                let service = ServiceTarget { docker: &docker, project: self.project, stored, bound: processors()? };
                let (captured, file) = Box::pin(postgres::capture(service, &database.name, self.deadline)).await?;
                captured.portable()?;
                let id = match existing {
                    Some(id) => {
                        claim.require_current().await?;
                        self.storage.discard_unfinished(&subject, |upload| upload == id).await?;
                        id
                    }
                    None => claim.intend(&operation, Timestamp::now(), Some(owner)).await?,
                };
                self.storage.save(&subject, id, &captured, file.path()).await?
            }
        };
        claim.complete(&operation, NativeReceipt::Backup { key: self.storage.key(&subject, archive.id) }, Timestamp::now()).await?;
        Ok(archive)
    }
}

impl Coverage {
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>]) -> Self {
        let excluded = instances.iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| exclusion(instance, share))).collect();
        Self { databases: databases(instances), excluded }
    }
}

fn databases(instances: &[Instance<impl ServicePlacement>]) -> BTreeSet<Database> {
    instances.iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| database(instance, share))).collect()
}

fn database(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Database> {
    (instance.placed.engine() == Some(ServiceEngine::Postgres) && matches!(share.kind, ShareKind::Database { .. }))
        .then(|| Database { instance: instance.name().clone(), name: share.native_name.clone() })
}

fn exclusion(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Exclusion> {
    let reason = match (&share.kind, instance.category) {
        (ShareKind::Database { .. }, _) if instance.placed.provider().is_some() => ExclusionReason::HostedPostgres,
        (ShareKind::Bucket(_), _) => ExclusionReason::ObjectStorage,
        (ShareKind::Prefix, ServiceKind::KeyValue) => ExclusionReason::KeyValue,
        _ => return None,
    };
    Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
}

pub(super) fn placement(
    document: &Document,
    named: &Environment,
) -> Result<zirbana_placement::placement::Placement<zirbana_placement::placement::Candidates, zirbana_placement::placement::Candidates>, DeploymentError> {
    zirbana_placement::placement::placed(document, named).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })
}

async fn inputs(document: &Document, named: &Environment, host: &Host) -> (Secrets, bool) {
    let wanted = crate::accounts::requirements::required(document, named, crate::accounts::requirements::Scope::Backup);
    let (held, _, native) = inventory::load_inputs(document, named, wanted, host).await;
    (held, native)
}

async fn storage(document: &Document, named: &Environment, accounts: &Accounts) -> Result<Repository<Metadata>, DeploymentError> {
    let backups = named.backup.as_ref().ok_or_else(|| BackupError::NoBucket(named.id.name().clone()))?;
    repository((&document.backend, named.id.name()), &backups.store, accounts).await
}

async fn repository((backend, environment): (&Name, &Name), bucket: &Store, accounts: &Accounts) -> Result<Repository<Metadata>, DeploymentError> {
    Ok(Repository::new(accounts.bucket_storage(bucket).await?, bucket.name().to_owned(), format!("{backend}/{environment}/backups/"), FORMAT))
}

fn unreached(machine: &Name) -> DeploymentError { DeploymentError::Unsupported { target: machine.clone(), reason: "no reachable recorded host for the PostgreSQL backup".to_owned() } }

fn unrecorded(database: &Database) -> DriverError { DriverError::from(PlanError::unrecorded(&database.instance)) }

// --- [RECOVERY]

pub async fn recover(run: &mut Run, document: &Document, target: &Target, host: &Host, request: &str) -> Result<Recovery, DeploymentError> {
    let deadline = run.deadline();
    run.bounded(async || {
        let home = EngineHome::User(&host.home);
        let (docker, project, database, record, credentials, machine) = match target.environment(document)? {
            None => {
                let resources = crate::plan::local_resources(document)?;
                let database = selected(document, &resources.instances, request)?;
                let project = checkout(&document.backend, &host.root);
                let record = local_services(host, &project, &document.backend).await?;
                (guest::connect(home).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?, project, database, record, host.registries(None), None)
            }
            Some(named) => {
                let placement = placement(document, named)?;
                let database = selected(document, &placement.resources.instances, request)?;
                let (held, native) = inventory::access_inputs(document, named, host).await;
                let accounts = Accounts::new(&held.names, native);
                let store = environment_store(document, host, &held).await?;
                let state = store.read(named.id.name()).await?;
                let machine = state.contents.volumes.get(&database.instance).ok_or_else(|| unrecorded(&database))?;
                state.contents.record.stored(&database.instance)?;
                let declared = named.machines.iter().find(|item| item.id.name() == machine).ok_or_else(|| unreached(machine))?;
                let project = project(&document.backend, named.id.name());
                let connection = remote::server::observe(&Connections::new(&host.home, &project, named, &accounts, &held.names), declared, &state).await?.connected(machine)?;
                let credentials = host.registries(held.docker_auth_config.as_ref());
                (Docker::connect(zirbana_docker::Host::from(&connection))?, project, database, state.contents.record, credentials, Some(machine.clone()))
            }
        };
        let service = ServiceTarget { docker: &docker, project: &project, stored: record.stored(&database.instance)?, bound: processors()? };
        let (captured, file) = Box::pin(postgres::capture(service, &database.name, deadline)).await?;
        Box::pin(postgres::restore(&docker, &database, &captured, &file, deadline, credentials)).await.map(|restored| Recovery { machine, ..restored })
    })
    .await
}

fn selected<P: ServicePlacement>(document: &Document, instances: &[Instance<P>], subject: &str) -> Result<Database, DeploymentError> {
    let missing = || DeploymentError::Destination { name: subject.to_owned(), reason: "choose a deployed PostgreSQL resource by app and key".to_owned() };
    let (app, key) = subject.split_once('.').ok_or_else(missing)?;
    let app = document.apps.iter().find(|declared| declared.id.name().as_ref() == app).ok_or_else(missing)?;
    let key = key.parse().map_err(|_| missing())?;
    match Bindings::new(instances).get(app, &key).map_err(DriverError::from)?.ok_or_else(missing)? {
        Binding::Service(binding) if matches!(binding.share.kind, ShareKind::Database { .. }) =>
            database(binding.instance, binding.share).ok_or_else(|| BackupError::Database(Database { instance: binding.instance.name().clone(), name: binding.share.native_name.clone() }).into()),
        _ => Err(missing()),
    }
}
