use core::fmt;
use std::collections::BTreeSet;
use std::io;
use std::time::Instant;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::environment::{BackupPolicy, Environment};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::ExistingBucket;
use zirbana::reference::{Id, Kind};
use zirbana::service::ServiceKind;
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_docker::Docker;
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Hosting, Instance, ShareKind};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget};
use zirbana_state::unit::Revision;

use crate::accounts::{Accounts, Secrets};
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::machines::connections::Connections;
use crate::ownership::{checkout, project};
use crate::plan::Target;
use crate::remote::environment_store;
use crate::requests::ArchiveId;
use crate::services::postgres::tools::HELPER_LIMIT;
use crate::{DeploymentError, DriverError, inventory, remote};

pub(super) mod postgres;
pub mod schedule;

use self::postgres::Metadata;

// --- [VALUES] --------------------------------------------------------------------------

const FORMAT: ArchiveFormat = ArchiveFormat { content_type: "application/x-tar", metadata_name: "zirbana-postgresql-snapshot" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Database {
    pub instance: Name,
    pub name: String,
}

impl fmt::Display for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}.{}", self.instance, self.name) }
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
}

#[derive(Debug, Serialize)]
pub struct Failure {
    pub database: Database,
    pub reason: String,
}

impl fmt::Display for Backups {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|archive| writeln!(formatter, "{archive}"))?;
        self.failures.iter().try_for_each(|failure| writeln!(formatter, "{}: {}", failure.database, failure.reason))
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
    pub restored: VerifiedRestore,
}

impl fmt::Display for Recovery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "Restored `{}.{}` from cluster {} at {} in an isolated PostgreSQL instance. {} relations, {} rows and {} large objects agreed with the source snapshot.",
            self.instance, self.database, self.source_system, self.captured, self.restored.relations, self.restored.rows, self.restored.large_objects,
        )
    }
}

struct ArchiveSource<'source> {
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
            let mut requested = databases(instances.iter().filter(|instance| matches!(instance.placed.form, Hosting::Machine { .. })));
            match selected {
                Some(database) if requested.contains(database) => requested = BTreeSet::from([database.clone()]),
                Some(database) => return Err(BackupError::Database(database.clone()).into()),
                None if requested.is_empty() => return Err(BackupError::NoDatabases(environment.clone()).into()),
                None => (),
            }
            let (held, native) = inputs(document, named, host).await;
            let accounts = Accounts::new(&held.names, native);
            let storage = storage(document, named, &accounts).await?;
            let store = environment_store(document, host, &held).await?;
            Ok::<_, DeploymentError>((requested, held, native, store, storage))
        })
        .await?;
    let holder = host.claimant(format_args!("backup create {environment}"))?;
    let mut claim = store.open(environment, &holder).await?;
    let result = run
        .bounded(async || {
            let accounts = Accounts::new(&held.names, native);
            let project = project(&document.backend, environment);
            let archive = ArchiveSource { project: &project, environment: named, held: &held, accounts: &accounts, storage: &storage, deadline };
            Box::pin(saved(requested, &storage, named.backup_policy, async |database| archive.save(database, &mut claim).await)).await
        })
        .await;
    crate::host::released(claim, result).await
}

async fn saved(
    requested: BTreeSet<Database>,
    storage: &Repository<Metadata>,
    policy: Option<BackupPolicy>,
    mut save: impl AsyncFnMut(&Database) -> Result<zirbana_backup::Archive, DeploymentError>,
) -> Result<Backups, DeploymentError> {
    let bound = processors()?;
    let mut report = Backups { archives: Vec::with_capacity(requested.len()), failures: Vec::new() };
    for database in requested {
        let failure = match save(&database).await {
            Ok(saved) => {
                let expired = futures::future::OptionFuture::from(policy.map(|policy| storage.retain(&saved, policy.keep, bound))).await.transpose();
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
    let id = match archive {
        ArchiveId::Exact(id) => id,
        ArchiveId::Latest => backups(run, document, environment, host, Some(database)).await?.archives.first().map(|latest| latest.id).ok_or_else(|| BackupError::NoArchive(database.clone()))?,
    };
    restore(run, document, environment, host, database, id, machine).await
}

async fn restore(run: &mut Run, document: &Document, environment: &Name, host: &Host, database: &Database, id: Uuid, machine: Option<&Name>) -> Result<Recovery, DeploymentError> {
    let deadline = run.deadline();
    run.bounded(async || {
        let named = crate::plan::environment(document, environment)?;
        let declared = machine.map(|name| named.machines.iter().find(|item| item.id.name() == name && item.uses_ssh()).ok_or_else(|| unreached(name))).transpose()?;
        let (held, native) = inputs(document, named, host).await;
        let accounts = Accounts::new(&held.names, native);
        let storage = storage(document, named, &accounts).await?;
        let destination = match declared {
            None => itertools::Either::Left(guest::connect(EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?),
            Some(declared) => itertools::Either::Right(declared),
        };
        let file = NamedTempFile::new()?;
        let metadata = storage.open(&database.subject(), id, file.reopen()?).await?;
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
        postgres::restore(&docker, database, &metadata, &file, deadline, held.docker_auth_config.as_ref().or(host.auth_config.as_ref())).await
    })
    .await
}

// --- [ARCHIVE SOURCE]

impl ArchiveSource<'_> {
    async fn save(&self, database: &Database, claim: &mut Claim<'_>) -> Result<zirbana_backup::Archive, DeploymentError> {
        let subject = database.subject();
        let target = OperationTarget::Backup { instance: database.instance.clone(), database: database.name.clone() };
        let pending = claim.state().journal().unsettled_for(&target, OperationAction::Backup).map(|(id, operation)| (id.clone(), operation.request()));
        let operation = pending.as_ref().map_or_else(|| OperationId { revision: Revision::new(Timestamp::now()), target, action: OperationAction::Backup }, |(id, _)| id.clone());
        let ready = futures::future::OptionFuture::from(pending.as_ref().map(|(_, id)| self.storage.find(&subject, *id))).await.transpose()?.flatten();
        let archive = match ready {
            Some(archive) => archive,
            None => {
                let machine = claim.state().volumes.get(&database.instance).ok_or_else(|| unrecorded(database))?.clone();
                let owner = Id::<{ Kind::Machine }>::try_from(machine.clone()).map_err(io::Error::other)?;
                let declared = self.environment.machines.iter().find(|item| item.id.name() == &machine).ok_or_else(|| unreached(&machine))?;
                claim.state().record.instances.contains_key(&database.instance).then_some(()).ok_or_else(|| unrecorded(database))?;
                let existing = match pending {
                    Some((_, id)) => {
                        claim.intend(&operation, Timestamp::now(), Some(owner.clone())).await?;
                        Some(id)
                    }
                    None => None,
                };
                let connections = Connections::new(self.project, self.environment, self.accounts, &self.held.names);
                let connection = remote::server::observe(&connections, declared, claim.state()).await?.connected(&machine)?;
                let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
                let record = claim.state().record.instances.get(&database.instance).ok_or_else(|| unrecorded(database))?;
                let (captured, file) = postgres::capture(&docker, self.project, database, record, Some(&connection), self.deadline).await?;
                let id = match existing {
                    Some(id) => {
                        claim.require_current().await?;
                        self.storage.discard_unfinished(&subject, id).await?;
                        id
                    }
                    None => claim.intend(&operation, Timestamp::now(), Some(owner)).await?,
                };
                captured.portable()?;
                self.storage.save(&subject, id, &captured, file.path(), file.as_file().metadata()?.len()).await?
            }
        };
        claim.complete(&operation, NativeReceipt::Backup { key: self.storage.key(&subject, archive.id) }, Timestamp::now()).await?;
        Ok(archive)
    }
}

fn databases<'declared, P: 'declared>(instances: impl IntoIterator<Item = &'declared Instance<P>>) -> BTreeSet<Database> {
    instances
        .into_iter()
        .filter(|instance| instance.category == ServiceKind::RelationalDatabase)
        .flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| match share.kind {
                ShareKind::Database { .. } => Some(Database { instance: instance.name().clone(), name: share.spelling.clone() }),
                _ => None,
            })
        })
        .collect()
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
    let bucket = named.backup.as_ref().ok_or_else(|| BackupError::NoBucket(named.id.name().clone()))?;
    repository((&document.backend, named.id.name()), bucket, accounts).await
}

async fn repository((backend, environment): (&Name, &Name), bucket: &ExistingBucket, accounts: &Accounts) -> Result<Repository<Metadata>, DeploymentError> {
    Ok(Repository::new(accounts.bucket_storage(bucket).await?, bucket.name().to_owned(), format!("{backend}/{environment}/backups/"), FORMAT))
}

fn remaining(deadline: Option<Instant>) -> core::time::Duration {
    deadline.map_or(HELPER_LIMIT, |end| end.saturating_duration_since(tokio::time::Instant::now().into_std()).max(core::time::Duration::from_millis(1)))
}

fn unreached(machine: &Name) -> DeploymentError { DeploymentError::Unsupported { target: machine.clone(), reason: "no reachable recorded host for the PostgreSQL backup".to_owned() } }

fn unrecorded(database: &Database) -> DriverError { DriverError::from(PlanError::Unrecorded { instance: database.instance.clone() }) }

// --- [RECOVERY]

pub async fn recover(run: &mut Run, document: &Document, target: &Target, host: &Host, request: &str) -> Result<Recovery, DeploymentError> {
    let deadline = run.deadline();
    run.bounded(async || {
        let home = EngineHome::User(&host.home);
        let local_engine = async || guest::connect(home).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() });
        let (docker, project, database, mut record, connection, auth) = match target.environment(document)? {
            None => {
                let resources = crate::plan::local_resources(document)?;
                let database = selected(document, &resources.instances, request)?;
                let project = checkout(&document.backend, &host.root);
                let record = zirbana_state::file::read(&host.records(&project), &document.backend).await?;
                (local_engine().await?, project, database, record, None, host.auth_config.clone())
            }
            Some(named) => {
                let placement = placement(document, named)?;
                let database = selected(document, &placement.resources.instances, request)?;
                let (held, native) = inventory::access_inputs(document, named, host).await;
                let accounts = Accounts::new(&held.names, native);
                let store = environment_store(document, host, &held).await?;
                let state = store.read(named.id.name()).await?;
                let machine = state.volumes.get(&database.instance).ok_or_else(|| unrecorded(&database))?;
                state.record.instances.contains_key(&database.instance).then_some(()).ok_or_else(|| unrecorded(&database))?;
                let declared = named.machines.iter().find(|item| item.id.name() == machine).ok_or_else(|| unreached(machine))?;
                let project = project(&document.backend, named.id.name());
                let connection = remote::server::observe(&Connections::new(&project, named, &accounts, &held.names), declared, &state).await?.connected(machine)?;
                let auth = held.docker_auth_config.or_else(|| host.auth_config.clone());
                (Docker::connect(zirbana_docker::Host::from(&connection))?, project, database, state.record, Some(connection), auth)
            }
        };
        let current = record.instances.remove(&database.instance).ok_or_else(|| unrecorded(&database))?;
        let (captured, file) = postgres::capture(&docker, &project, &database, &current, connection.as_ref(), deadline).await?;
        postgres::restore(&docker, &database, &captured, &file, deadline, auth.as_ref()).await
    })
    .await
}

fn selected<P>(document: &Document, instances: &[Instance<P>], subject: &str) -> Result<Database, DeploymentError> {
    let missing = || DeploymentError::Destination { name: subject.to_owned(), reason: "choose a deployed PostgreSQL need by app and key".to_owned() };
    let (app, key) = subject.split_once('.').ok_or_else(missing)?;
    let app = document.apps.iter().find(|declared| declared.id.name().as_ref() == app).ok_or_else(missing)?;
    let key = key.parse().map_err(|_| missing())?;
    match Bindings::new(instances).get(app, &key).map_err(DriverError::from)?.ok_or_else(missing)? {
        Binding::Service(binding) if matches!(binding.share.kind, ShareKind::Database { .. }) => Ok(Database { instance: binding.instance.name().clone(), name: binding.share.spelling.clone() }),
        _ => Err(missing()),
    }
}
