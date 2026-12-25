use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Segment};
use zirbana_backup::{Archive, ArchiveFormat, Capture, Hold, Repository, RepositoryError, Subject, Unread};
use zirbana_docker::{Docker, DockerError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup::{Snapshot, VerifiedRestore};
use zirbana_postgres::docker::rehearse;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::{AuthConfig, Client};

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, Accounts};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::ownership::NAMESPACE;
use crate::plan::{Target, placement};
use crate::requests::backups::ArchiveId;
use crate::services::ServiceTarget;
use crate::state::{Claim, claimed};
use crate::storage::refused;

// --- [MODULES] -------------------------------------------------------------------------

pub mod removal;
pub mod schedule;

// --- [VALUES] --------------------------------------------------------------------------

const FORMAT: ArchiveFormat = ArchiveFormat { content_type: "application/x-tar", metadata_name: "snapshot" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, clap::Args, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{instance}/{name}")]
pub struct Database {
    #[arg(long, required = false, requires = "name")]
    pub instance: Name,
    #[arg(long = "database", required = false, requires = "instance")]
    pub name: String,
}

impl Database {
    fn of(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        let is_managed = instance.placed.engine() == Some(ServiceEngine::Postgres) && matches!(share.kind, ShareKind::Database { .. });
        is_managed.then(|| Self { instance: instance.name().clone(), name: share.object().to_owned() })
    }

    fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }

    fn unmanaged(&self) -> DeploymentError { DeploymentError::Destination { name: self.to_string(), reason: "the environment runs no host-managed PostgreSQL database with this name".to_owned() } }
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

impl Coverage {
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>]) -> Self {
        let excluded = shares(instances).filter_map(|(instance, share)| {
            let reason = match (&share.kind, instance.category) {
                (ShareKind::Database { .. }, _) if instance.placed.provider().is_some() => ExclusionReason::HostedPostgres,
                (ShareKind::Bucket(_), _) => ExclusionReason::ObjectStorage,
                (ShareKind::Prefix, ServiceKind::Resource(ResourceKind::Kv)) => ExclusionReason::KeyValue,
                _ => return None,
            };
            Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
        });
        Self { databases: shares(instances).filter_map(|(instance, share)| Database::of(instance, share)).collect(), excluded: excluded.collect() }
    }
}

fn shares<P>(instances: &[Instance<P>]) -> impl Iterator<Item = (&Instance<P>, &Share)> { instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))) }

#[derive(Debug, Default, Serialize)]
pub struct Backups {
    pub archives: Vec<Archive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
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

impl Failure {
    fn new(database: Database, source: DeploymentError) -> Self { Self { database, reason: std::error::Report::new(source).to_string() } }
}

#[derive(Serialize, Deserialize)]
struct Submission {
    database: Database,
    store: Store,
}

impl Backups {
    pub fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let incomplete = (!self.failures.is_empty()).then_some(DeploymentError::IncompleteBackup);
        incomplete.into_iter().chain(self.unread.into_iter().map(|unread| DeploymentError::Unread(Box::new(unread))))
    }
}

impl fmt::Display for Backups {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|Archive { subject, id, captured, bytes, hold, .. }| {
            write!(out, "{subject}  {id}  {captured}  {}", bytesize::ByteSize(*bytes))?;
            match hold {
                Some(Hold::Until(until)) => writeln!(out, "  held until {until}"),
                Some(Hold::Indefinite) => writeln!(out, "  held"),
                None => writeln!(out),
            }
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}", DeploymentError::Unread(Box::new(unread.clone()))))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}: {}", failure.database, failure.reason))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub database: Database,
    pub source: Snapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    pub restored: VerifiedRestore,
}

impl fmt::Display for Recovery {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { database, source, archive, machine, restored } = self;
        write!(out, "Restored `{database}` as captured on cluster {} at {}", source.system, source.captured)?;
        archive.iter().try_for_each(|archive| write!(out, " from archive {archive}"))?;
        out.write_str(" in an isolated PostgreSQL instance")?;
        machine.iter().try_for_each(|machine| write!(out, " on {machine}"))?;
        let VerifiedRestore { relations, rows, large_objects, changed } = restored;
        writeln!(
            out,
            ". It holds {relations} relations, {rows} rows and {large_objects} large objects. Rows, large objects, sequences and locale match the source, and PostgreSQL consistency checks passed."
        )?;
        changed.iter().try_for_each(|difference| writeln!(out, "{difference}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BACKUP]

pub async fn backup(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Backups, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let instances = placement(document, named, &state.native())?.resources.instances;
    let covered = Coverage::of(&instances);
    let requested = match selected {
        Some(database) => covered.databases.contains(database).then(|| Coverage { databases: BTreeSet::from([database.clone()]), ..Coverage::default() }).ok_or_else(|| database.unmanaged())?,
        None if covered.databases.is_empty() => return Err(Site::from(&named.id).key("backup").refuse("covers no host-managed PostgreSQL database").into()),
        None => covered,
    };
    let owners = shares(&instances)
        .filter_map(|(instance, share)| Some((Database::of(instance, share)?, &share.owner)))
        .filter(|(database, _)| requested.databases.contains(database))
        .collect::<BTreeMap<_, _>>();
    let servers = owners.keys().map(|database| claimed(&state.services.address(&database.instance)));
    let scope = zirbana_state::Scope::write(owners.values()).reading(servers);
    let (store, storage) = (destination(named)?, run.bounded(async || storage(&operator, named).await).await?);
    let keep = named.backup.as_ref().and_then(|backups| backups.schedule).map(|schedule| schedule.keep);
    let saving = operator.claimed(run, scope, format!("backup create {environment}"), async |claim| {
        let save = async |database: &Database| {
            let owner = owners.get(database).ok_or_else(|| database.unmanaged())?;
            Box::pin(recorded(run, &operator, (store, &storage), database, owner, claim)).await
        };
        saved(run, requested, &storage, keep, save).await
    });
    saving.await
}

async fn saved(
    run: &Run,
    Coverage { databases, excluded }: Coverage,
    storage: &Repository,
    keep: Option<NonZero<usize>>,
    save: impl AsyncFn(&Database) -> Result<Archive, DeploymentError>,
) -> Result<Backups, DeploymentError> {
    let save_one = async |database: &Database| {
        let (archive, unread, failure) = match DeploymentError::contained(run.bounded(async || save(database).await).await)? {
            Ok(archive) => {
                let expiring = OptionFuture::from(keep.map(|keep| expire(storage, &archive, keep, run.parallel)));
                let (unread, failure) = run.bounded(async || expiring.await.transpose()).await.map_or_else(|source| (Vec::new(), Some(source)), Option::unwrap_or_default);
                (Some(archive), unread, failure)
            }
            Err(source) => (None, Vec::new(), Some(source)),
        };
        Ok::<_, DeploymentError>((archive, unread, failure.map(|source| Failure::new(database.clone(), source))))
    };
    let databases = databases.into_iter().collect::<Vec<_>>();
    let servers = stream::iter(databases.chunk_by(|one, other| one.instance == other.instance));
    let archiving = servers.map(async |server| stream::iter(server).then(async |database| save_one(database).await).try_collect::<Vec<_>>().await);
    let outcomes = run.unlimited().bounded(async || archiving.buffered(run.parallel.get()).try_collect::<Vec<_>>().await).await?;
    let (archives, unread, failures): (Vec<_>, Vec<_>, Vec<_>) = outcomes.into_iter().flatten().collect();
    Ok(Backups { archives: archives.into_iter().flatten().collect(), unread: unread.into_iter().flatten().collect(), failures: failures.into_iter().flatten().collect(), excluded })
}

async fn expire(storage: &Repository, archive: &Archive, keep: NonZero<usize>, bound: NonZero<usize>) -> Result<(Vec<Unread>, Option<DeploymentError>), DeploymentError> {
    let Archive { subject, id, captured, .. } = archive;
    let (archives, unread) = storage.list(Some(subject), bound).await?;
    let is_kept = archives.iter().take(keep.get()).any(|held| held.id == *id);
    let misdated = || {
        let newer = format!("the {keep} newest archives of {subject} are dated after this one of {captured}, so none was removed");
        DeploymentError::Reported(format!("{newer}. Check its server's clock, then plan the removal of the archives with a wrong date with `backup remove`"))
    };
    let failure = if is_kept { storage.retain(subject, keep, bound).await.err().map(DeploymentError::from) } else { Some(misdated()) };
    Ok((unread, failure))
}

async fn recorded(run: &Run, operator: &Operator<'_>, (store, storage): (&Store, &Repository), database: &Database, owner: &Address, claim: &Claim) -> Result<Archive, DeploymentError> {
    let (subject, state, address) = (database.subject(), claim.state(), &owner.child(Segment::Backup));
    let (backend, environment) = (&operator.document.backend, &operator.name());
    let earlier = state.record(address).and_then(Record::open);
    OptionFuture::from(earlier.map(|earlier| settle((backend, environment), &operator.accounts, claim, address, earlier))).await.transpose()?;
    let docker = operator.docker(operator.machine_of(&database.instance, &state)?, &state).await?;
    let service = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: run.parallel };
    let (captured, file) = capture(service, &database.name).await?;
    let submission = serde_json::to_value(Submission { database: database.clone(), store: store.clone() })?;
    let id = claim.record(address, |held| held.intend(Action::Run, Value::Null, submission)).await?;
    let archive = storage.save(Capture { subject: &subject, id, captured: captured.captured, description: &captured, file: file.path(), retain_until: None }).await?;
    let outputs = stored(storage, &subject, id)?;
    claim.record(address, |held| held.complete(outputs)).await?;
    Ok(archive)
}

pub(crate) async fn settle((backend, environment): (&Name, &Name), accounts: &Accounts, claim: &Claim, address: &Address, request: &Request<Address>) -> Result<Option<Outputs>, DeploymentError> {
    let submission = request.receipt.as_ref().ok_or_else(|| refused(address, "has no recorded destination"))?;
    let Submission { database, store } = serde_path_to_error::deserialize(submission)?;
    let (subject, id) = (database.subject(), request.id);
    let asking = async {
        let storage = repository(backend, environment, &store, accounts).await?;
        storage.discard_unfinished(&subject, |upload, _| upload == id, NonZero::<usize>::MIN).await?;
        let found = storage.find(&subject, id).await?;
        Ok::<_, DeploymentError>(found.map(|_| stored(&storage, &subject, id)).transpose()?)
    };
    let unanswered = |source: DeploymentError| source.during(format!("ask {store} for an earlier archive. If that store is gone, `state settle {environment} {id} --absent` closes its request"));
    let outputs = asking.await.map_err(unanswered)?;
    let settling = claim.record(address, |held| match &outputs {
        Some(outputs) => held.complete(outputs.clone()),
        None => held.reject(format!("{store} holds no archive of it")),
    });
    settling.await?;
    Ok(outputs)
}

fn stored(storage: &Repository, subject: &Subject, id: Uuid) -> Result<Outputs, serde_json::Error> { Outputs::default().with("archive", &storage.key(subject, id)) }

pub async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>) -> Result<Backups, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    run.bounded(async || {
        let (archives, unread) = storage(&operator, named).await?.list(selected.map(Database::subject).as_ref(), run.parallel).await?;
        Ok(Backups { archives, unread, ..Backups::default() })
    })
    .await
}

fn destination(named: &Environment) -> Result<&Store, DeploymentError> {
    let backups = named.backup.as_ref().ok_or_else(|| Site::from(&named.id).refuse("declares no backup destination"))?;
    Ok(&backups.store)
}

async fn storage(operator: &Operator<'_>, named: &Environment) -> Result<Repository, DeploymentError> {
    repository(&operator.document.backend, named.id.name(), destination(named)?, &operator.accounts).await
}

async fn repository(backend: &Name, environment: &Name, store: &Store, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    let archives = accounts.open(store).await?.archives.ok_or_else(|| AccountError::Unavailable { target: store.to_string(), missing: "files, so it holds no archives" })?;
    Ok(Repository::new(archives, format!("{backend}/{environment}/backups/"), FORMAT))
}

// --- [RECOVERY]

pub async fn verify(run: &Run, document: &Document, environment: &Name, host: &Host, database: &Database, archive: ArchiveId, machine: Option<&Name>) -> Result<Recovery, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    run.bounded(async || {
        let (storage, subject) = (storage(&operator, named).await?, database.subject());
        let finding = async {
            match archive {
                ArchiveId::Exact(id) => Ok(storage.find(&subject, id).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id })?),
                ArchiveId::Latest => storage.latest(&subject).await?.ok_or_else(|| DeploymentError::NoArchive(database.clone())),
            }
        };
        let connecting = async {
            let state = OptionFuture::from(machine.map(|_| operator.state())).await.transpose()?.unwrap_or_default();
            operator.docker(machine, &state).await
        };
        let (found, connected) = tokio::join!(finding, connecting);
        let (found, docker) = both(found, connected)?;
        let source = found.read_description::<Snapshot>()?;
        let file = NamedTempFile::new()?;
        storage.open(&found, file.reopen()?).await?;
        let restored = restore(&docker, &source, &file, operator.registries()).await?;
        Ok(Recovery { database: database.clone(), source, archive: Some(found.id), machine: machine.cloned(), restored })
    })
    .await
}

pub async fn recover(run: &Run, document: &Document, target: &Target, host: &Host, request: &Address) -> Result<Recovery, DeploymentError> {
    let environment = target.environment(document)?;
    let operator = Operator::open(run, document, environment, host, Scope::Access).await?;
    run.bounded(async || {
        let state = operator.state().await?;
        let database = match environment {
            None => selected(document, &crate::plan::local_resources(document, &state.native())?.instances, request),
            Some(named) => selected(document, &placement(document, named, &state.native())?.resources.instances, request),
        }?;
        let machine = operator.machine_of(&database.instance, &state)?;
        let docker = operator.docker(machine, &state).await?;
        let (source, file) = capture(ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: run.parallel }, &database.name).await?;
        let restored = restore(&docker, &source, &file, operator.registries()).await?;
        Ok(Recovery { database, source, archive: None, machine: machine.cloned(), restored })
    })
    .await
}

fn selected<P: ServicePlacement>(document: &Document, instances: &[Instance<P>], request: &Address) -> Result<Database, DeploymentError> {
    let missing = || DeploymentError::Destination { name: request.to_string(), reason: "choose a deployed PostgreSQL resource of an app".to_owned() };
    let [Segment::App(app), Segment::Database(key)] = request.segments() else { return Err(missing()) };
    let app = document.apps.iter().find(|declared| declared.id.name() == app).ok_or_else(missing)?;
    match Bindings::new(instances).get(app, key)?.ok_or_else(missing)? {
        Binding::Service(binding) if matches!(binding.share.kind, ShareKind::Database { .. }) =>
            Database::of(binding.instance, binding.share).ok_or_else(|| Database { instance: binding.instance.name().clone(), name: binding.share.object().to_owned() }.unmanaged()),
        _ => Err(missing()),
    }
}

// --- [SNAPSHOTS]

async fn capture(target: ServiceTarget<'_>, database: &str) -> Result<(Snapshot, NamedTempFile), DeploymentError> {
    let file = NamedTempFile::new()?;
    let mut archive = tokio::fs::File::from_std(file.reopen()?);
    let snapshot = Box::pin(target.postgres()?.dump(database, &mut archive)).await?;
    archive.flush().await?;
    portable(&snapshot)?;
    Ok((snapshot, file))
}

async fn restore(docker: &Docker, snapshot: &Snapshot, file: &NamedTempFile, credentials: AuthConfig) -> Result<VerifiedRestore, DeploymentError> {
    let (reference, platform) = (portable(snapshot)?, docker.daemon().await?.platform);
    let image = match docker.image(&snapshot.image, Some(&platform)).await? {
        Some(found) => found,
        None => docker.acquire(&Client::new(credentials).resolve(&reference).await?.0, Some(&platform)).await?,
    };
    Ok(Box::pin(rehearse(docker, &NAMESPACE, image.id.as_ref(), snapshot, tokio::fs::File::from_std(file.reopen()?))).await?)
}

fn portable(snapshot: &Snapshot) -> Result<Reference, DockerError> {
    let reference = snapshot.image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some());
    reference.ok_or_else(|| DockerError::Missing { subject: format!("a portable repository digest of `{}`", snapshot.image) })
}
