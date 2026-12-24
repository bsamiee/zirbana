use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use futures::future::OptionFuture;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::{BackupPolicy, Environment};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::ExistingBucket;
use zirbana::reference::{Id, Kind, Owner};
use zirbana_backup::{Archive, ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Target;
use crate::record::Deployed;
use crate::requests::ArchiveId;
use crate::services::ServiceTarget;

pub(super) mod postgres;
pub mod schedule;

pub use self::postgres::Metadata;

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
    pub resource: Owner,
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

#[derive(Debug, Default, Serialize)]
pub struct Backups {
    pub archives: Vec<Archive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, Serialize)]
pub struct Failure {
    pub database: Database,
    pub reason: String,
}

impl Backups {
    #[must_use]
    pub fn failure(&self) -> Option<DeploymentError> { (!self.failures.is_empty()).then(|| BackupError::Incomplete.into()) }
}

impl fmt::Display for Backups {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|Archive { subject, id, stored, bytes }| writeln!(formatter, "{subject}  {id}  {stored}  {}", bytesize::ByteSize(*bytes)))?;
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
    #[error("one or more PostgreSQL backups failed")]
    Incomplete,
}

impl Database {
    fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub database: Database,
    #[serde(flatten)]
    pub source: Metadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    pub restored: VerifiedRestore,
}

impl fmt::Display for Recovery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Restored `{}` as captured on cluster {} at {}", self.database, self.source.source_system, self.source.captured)?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BACKUP]

pub async fn backup(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Backups, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let coverage = Coverage::of(&placement(document, named)?.resources.instances);
    let requested = match selected {
        Some(database) if coverage.databases.contains(database) => Coverage { databases: BTreeSet::from([database.clone()]), ..Coverage::default() },
        Some(database) => return Err(BackupError::Database(database.clone()).into()),
        None if coverage.databases.is_empty() => return Err(BackupError::NoDatabases(environment.clone()).into()),
        None => coverage,
    };
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    let storage = run.bounded(async || storage(&operator, named).await).await?;
    Box::pin(operator.claimed(run, format_args!("backup create {environment}"), async |claim| {
        Box::pin(saved(requested, &storage, named.backup_policy, run.parallel, async |database| Box::pin(recorded(run, &operator, &storage, database, claim)).await)).await
    }))
    .await
}

async fn saved(
    Coverage { databases, excluded }: Coverage,
    storage: &Repository<Metadata>,
    policy: Option<BackupPolicy>,
    bound: NonZero<usize>,
    mut save: impl AsyncFnMut(&Database) -> Result<Archive, DeploymentError>,
) -> Result<Backups, DeploymentError> {
    let mut report = Backups { excluded, ..Backups::default() };
    for database in databases {
        let failure = match save(&database).await {
            Ok(saved) => {
                let expired = OptionFuture::from(policy.map(|policy| storage.retain(&saved.subject, policy.keep, bound))).await.transpose();
                report.archives.push(saved);
                expired.err().map(DeploymentError::from)
            }
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(source) => Some(source),
        };
        report.failures.extend(failure.map(|source| Failure { database, reason: std::error::Report::new(source).to_string() }));
    }
    Ok(report)
}

async fn recorded(run: &Run, operator: &Operator<'_>, storage: &Repository<Metadata>, database: &Database, claim: &mut Claim<'_, Deployed>) -> Result<Archive, DeploymentError> {
    let subject = database.subject();
    let target = OperationTarget::Backup { instance: database.instance.clone(), database: database.name.clone() };
    let pending = claim.state().journal().unsettled_for(&target, OperationAction::Backup).map(|(id, operation)| (id.clone(), operation.request()));
    let operation = pending.as_ref().map_or_else(|| OperationId { revision: Revision::new(Timestamp::now()), target, action: OperationAction::Backup }, |(id, _)| id.clone());
    let ready = OptionFuture::from(pending.as_ref().map(|(_, id)| storage.find(&subject, *id))).await.transpose()?.flatten();
    let archive = match ready {
        Some(archive) => archive,
        None => {
            let machine = operator.machine_of(&database.instance, claim.state())?.cloned();
            let owner = machine.clone().map(Id::<{ Kind::Machine }>::try_from).transpose().map_err(io::Error::other)?;
            let record = claim.state().contents.record.clone();
            let stored = record.stored(&database.instance)?;
            OptionFuture::from(pending.as_ref().map(|_| claim.intend(&operation, Timestamp::now(), owner.clone()))).await.transpose()?;
            let docker = operator.docker(machine.as_ref(), claim.state()).await?;
            let service = ServiceTarget { docker: &docker, project: &operator.project, stored, bound: run.parallel };
            archive(service, storage, database, run.deadline(), async || match pending {
                Some((_, id)) => {
                    claim.require_current().await?;
                    storage.discard_unfinished(&subject, |upload| upload == id).await?;
                    Ok(id)
                }
                None => Ok(claim.intend(&operation, Timestamp::now(), owner).await?),
            })
            .await?
        }
    };
    claim.complete(&operation, NativeReceipt::Backup { key: storage.key(&subject, archive.id) }, Timestamp::now()).await?;
    Ok(archive)
}

async fn archive(
    service: ServiceTarget<'_>,
    storage: &Repository<Metadata>,
    database: &Database,
    deadline: Option<Instant>,
    request: impl AsyncFnOnce() -> Result<Uuid, DeploymentError>,
) -> Result<Archive, DeploymentError> {
    let (captured, file) = Box::pin(postgres::capture(service, &database.name, deadline)).await?;
    captured.portable()?;
    Ok(storage.save(&database.subject(), request().await?, &captured, file.path()).await?)
}

pub async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Backups, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    run.bounded(async || Ok(Backups { archives: storage(&operator, named).await?.list(selected.map(Database::subject).as_ref()).await?, ..Backups::default() })).await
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

async fn storage(operator: &Operator<'_>, named: &Environment) -> Result<Repository<Metadata>, DeploymentError> {
    let bucket = named.backup.as_ref().ok_or_else(|| BackupError::NoBucket(named.id.name().clone()))?;
    repository((&operator.document.backend, named.id.name()), bucket, &operator.accounts).await
}

async fn repository((backend, environment): (&Name, &Name), bucket: &ExistingBucket, accounts: &Accounts) -> Result<Repository<Metadata>, DeploymentError> {
    Ok(Repository::new(accounts.bucket_storage(bucket).await?, bucket.name().to_owned(), format!("{backend}/{environment}/backups/"), FORMAT))
}

// --- [RECOVERY]

pub async fn verify(run: &Run, document: &Document, environment: &Name, host: &Host, database: &Database, archive: ArchiveId, machine: Option<&Name>) -> Result<Recovery, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    run.bounded(async || {
        let storage = storage(&operator, named).await?;
        let subject = database.subject();
        let id = match archive {
            ArchiveId::Exact(id) => id,
            ArchiveId::Latest => storage.list(Some(&subject)).await?.first().map(|latest| latest.id).ok_or_else(|| BackupError::NoArchive(database.clone()))?,
        };
        let state = OptionFuture::from(machine.map(|_| operator.state())).await.transpose()?.unwrap_or_default();
        let docker = operator.docker(machine, &state).await?;
        let file = NamedTempFile::new()?;
        let source = storage.open(&subject, id, file.reopen()?).await?;
        source.portable()?;
        let restored = postgres::restore(&docker, database, &source, &file, run.deadline(), operator.registry_login()).await?;
        Ok(Recovery { database: database.clone(), source, archive: Some(id), machine: machine.cloned(), restored })
    })
    .await
}

pub async fn recover(run: &Run, document: &Document, target: &Target, host: &Host, request: &str) -> Result<Recovery, DeploymentError> {
    let environment = target.environment(document)?;
    let database = match environment {
        None => selected(document, &crate::plan::local_resources(document)?.instances, request),
        Some(named) => selected(document, &placement(document, named)?.resources.instances, request),
    }?;
    let operator = Operator::open(run, document, environment, host, Scope::Access).await?;
    run.bounded(async || {
        let state = operator.state().await?;
        let machine = operator.machine_of(&database.instance, &state)?;
        let docker = operator.docker(machine, &state).await?;
        let service = ServiceTarget { docker: &docker, project: &operator.project, stored: state.contents.record.stored(&database.instance)?, bound: run.parallel };
        let (source, file) = Box::pin(postgres::capture(service, &database.name, run.deadline())).await?;
        let restored = postgres::restore(&docker, &database, &source, &file, run.deadline(), operator.registry_login()).await?;
        Ok(Recovery { database, source, archive: None, machine: machine.cloned(), restored })
    })
    .await
}

fn selected<P: ServicePlacement>(document: &Document, instances: &[Instance<P>], subject: &str) -> Result<Database, DeploymentError> {
    let missing = || DeploymentError::Destination { name: subject.to_owned(), reason: "choose a deployed PostgreSQL resource by app and key".to_owned() };
    let (app, key) = subject.split_once('.').ok_or_else(missing)?;
    let app = document.apps.iter().find(|declared| declared.id.name().as_ref() == app).ok_or_else(missing)?;
    let key = key.parse().map_err(|_| missing())?;
    match Bindings::new(instances).get(app, &key)?.ok_or_else(missing)? {
        Binding::Service(binding) if matches!(binding.share.kind, ShareKind::Database { .. }) =>
            database(binding.instance, binding.share).ok_or_else(|| BackupError::Database(Database { instance: binding.instance.name().clone(), name: binding.share.native_name.clone() }).into()),
        _ => Err(missing()),
    }
}
