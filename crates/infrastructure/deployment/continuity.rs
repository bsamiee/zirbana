use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Name, VariableName};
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
use zirbana_registry::Client;
use zirbana_valkey::container::{Dataset, Engine};

use self::data::Data;
use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::ownership::NAMESPACE;
use crate::plan::{Target, placement};
use crate::requests::backups::ArchiveId;
use crate::services::{ServiceTarget, valkey};
use crate::state::{Claim, claimed};
use crate::storage::refused;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod data;
pub(crate) mod lost_machine;
pub(crate) mod pruning;
pub mod removal;
pub(crate) mod replacement;
pub mod restoration;
pub(crate) mod schedule;
pub mod service_restore;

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
    const KEY_VALUE: &str = "0";

    fn of(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        let name = match (instance.placed.engine()?, &share.kind) {
            (ServiceEngine::Postgres, ShareKind::Database { .. }) => share.object(),
            (ServiceEngine::Valkey | ServiceEngine::Redis, ShareKind::Prefix) if instance.category == ServiceKind::Resource(ResourceKind::Kv) => Self::KEY_VALUE,
            _ => return None,
        };
        Some(Self { instance: instance.name().clone(), name: name.to_owned() })
    }

    pub(crate) fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }

    fn unmanaged(&self) -> DeploymentError {
        DeploymentError::Destination { name: self.to_string(), reason: "no machine of the environment runs a PostgreSQL database or key-value store with this name".to_owned() }
    }
}

#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Coverage {
    pub databases: BTreeSet<Database>,
    pub resources: BTreeSet<Address>,
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{resource} on {instance} ({reason})")]
pub struct Exclusion {
    pub resource: Address,
    pub instance: Name,
    pub reason: ExclusionReason,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExclusionReason {
    #[display("provider-hosted PostgreSQL")]
    HostedPostgres,
    #[display("object storage")]
    ObjectStorage,
    #[display("retained service data")]
    RetainedService,
    #[display("retained file storage")]
    RetainedVolume,
    #[display("another resource holds its archive address")]
    Occupied,
}

impl Coverage {
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: Option<&crate::state::Snapshot>) -> Self {
        let excluded = instances.iter().flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| {
                let reason = match &share.kind {
                    ShareKind::Database { .. } if instance.placed.provider().is_some() => ExclusionReason::HostedPostgres,
                    ShareKind::Bucket(_) if instance.placed.engine().is_none() => ExclusionReason::ObjectStorage,
                    _ => return None,
                };
                Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
            })
        });
        let (databases, owners): (BTreeSet<_>, BTreeSet<_>) = databases(instances).map(|(database, share)| (database, &share.owner)).unzip();
        let requested = data::subjects(instances, named.volumes.iter().map(|volume| (&volume.id).into()));
        let (resources, unavailable): (BTreeSet<_>, Vec<_>) = requested.partition_map(|source| {
            let owner = source.owner();
            let Some(state) = state.filter(|state| !source.covered(state)) else { return Either::Left(owner.clone()) };
            let instance = source.machine(state).unwrap_or_else(|| named.id.name()).clone();
            let reason = match source {
                Data::Volume(_) if data::owns_archive(state, owner) => ExclusionReason::RetainedService,
                _ => ExclusionReason::Occupied,
            };
            Either::Right(Exclusion { resource: owner.clone(), instance, reason })
        });
        let Some(state) = state else { return Self { databases, resources, excluded: excluded.collect() } };
        let uncovered = |owner: &Address| !owners.contains(owner) && !resources.contains(owner);
        let retained = state.services.instances.iter().filter(|(_, held)| held.keeps_data());
        let mounted = retained.clone().flat_map(|(name, held)| {
            let volume = held.volume.as_deref().and_then(|volume| state.volumes.owner(volume)).cloned();
            core::iter::once(held.address(name)).chain(volume)
        });
        let declared = instances.iter().filter_map(|instance| instance.volume.as_ref().map(Address::from));
        let managed = declared.chain(mounted).chain(unavailable.iter().map(|entry| entry.resource.clone())).collect::<BTreeSet<_>>();
        let services = retained
            .flat_map(|(name, held)| held.data(name).into_iter().filter(uncovered).map(move |resource| Exclusion { resource, instance: name.clone(), reason: ExclusionReason::RetainedService }));
        let volumes = state.volumes.0.keys().map(|point| &point.replica).filter(|replica| uncovered(&replica.owner) && !managed.contains(&replica.owner));
        let volumes = volumes.filter_map(|replica| Some(Exclusion { resource: replica.owner.clone(), instance: replica.machine.clone()?, reason: ExclusionReason::RetainedVolume }));
        let excluded = excluded.chain(services).chain(volumes).chain(unavailable).collect();
        Self { databases, resources, excluded }
    }

    pub(crate) const fn is_empty(&self) -> bool { self.databases.is_empty() && self.resources.is_empty() }
}

#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Backups {
    pub archives: Vec<Archive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Failure {
    pub subject: Subject,
    pub reason: String,
}

impl Failure {
    fn new(subject: Subject, source: DeploymentError) -> Self { Self { subject, reason: std::error::Report::new(source).to_string() } }
}

#[derive(Serialize, Deserialize)]
struct Submission {
    #[serde(flatten)]
    source: SubmissionSource,
    store: Store,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SubmissionSource {
    Database { database: Database },
    Data { subject: Subject },
}

impl SubmissionSource {
    fn subject(&self) -> Subject {
        match self {
            Self::Database { database } => database.subject(),
            Self::Data { subject } => subject.clone(),
        }
    }
}

impl Backups {
    pub fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let incomplete = (!self.failures.is_empty()).then_some(DeploymentError::IncompleteBackup);
        incomplete.into_iter().chain(self.unread.into_iter().map(|unread| DeploymentError::Unread(Box::new(unread))))
    }
}

impl ArchiveId {
    fn matches(&self, archive: Uuid, revision: Option<&str>) -> bool {
        match self {
            Self::Latest => true,
            Self::Exact { id, version } => *id == archive && (version.is_none() || version.as_deref() == revision),
        }
    }

    async fn find(&self, repository: &Repository, subject: Subject, missing: impl FnOnce() -> DeploymentError) -> Result<Archive, DeploymentError> {
        match self {
            Self::Exact { id, version } => Ok(repository.find_version(&subject, *id, version.as_deref()).await?.ok_or_else(|| RepositoryError::Missing { subject, id: *id })?),
            Self::Latest => repository.latest(&subject).await?.ok_or_else(missing),
        }
    }
}

fn archive_id(id: Uuid, version: Option<&str>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{id}")?;
        version.into_iter().try_for_each(|version| write!(out, "@{version}"))
    })
}

impl fmt::Display for Backups {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|Archive { subject, id, version, captured, is_scheduled, bytes, hold, .. }| {
            write!(out, "{subject}  {}  {captured}  {}  {}", archive_id(*id, version.as_deref()), bytesize::ByteSize(*bytes), if *is_scheduled { "scheduled" } else { "on request" })?;
            match hold {
                Some(Hold::Until(until)) => writeln!(out, "  held until {until}"),
                Some(Hold::Indefinite) => writeln!(out, "  held"),
                None => writeln!(out),
            }
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}", DeploymentError::Unread(Box::new(unread.clone()))))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}: {}", failure.subject, failure.reason))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub database: Database,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Name>,
    #[serde(flatten)]
    pub rehearsal: Rehearsal,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Rehearsal {
    Postgres { source: Snapshot, restored: VerifiedRestore },
    Valkey { source: Dataset, keys: u64 },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Postgres(Snapshot),
    Valkey(Dataset),
}

impl Source {
    fn matches(&self, database: &Database, engine: ServiceEngine) -> bool {
        match self {
            Self::Postgres(snapshot) => engine == ServiceEngine::Postgres && snapshot.database == database.name,
            Self::Valkey(dataset) => database.name == Database::KEY_VALUE && key_value(engine) == Some(dataset.engine),
        }
    }

    const fn captured(&self) -> Timestamp {
        match self {
            Self::Postgres(snapshot) => snapshot.captured,
            Self::Valkey(dataset) => dataset.captured,
        }
    }

    fn portable(&self) -> Result<Reference, DockerError> {
        let (Self::Postgres(Snapshot { image, .. }) | Self::Valkey(Dataset { image, .. })) = self;
        let reference = image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some());
        reference.ok_or_else(|| DockerError::Missing { subject: format!("a portable repository digest of `{image}`") })
    }
}

impl fmt::Display for Recovery {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { database, archive, version, machine, rehearsal } = self;
        let place = fmt::from_fn(|line| {
            archive.iter().try_for_each(|archive| write!(line, " from archive {}", archive_id(*archive, version.as_deref())))?;
            line.write_str(" in an isolated server")?;
            machine.iter().try_for_each(|machine| write!(line, " on {machine}"))
        });
        match rehearsal {
            Rehearsal::Postgres { source, restored: VerifiedRestore { relations, rows, large_objects, changed } } => {
                writeln!(
                    out,
                    "Restored `{database}` as captured on cluster {} at {}{place}. It holds {relations} relations, {rows} rows and {large_objects} large objects. \
                     Rows, large objects, sequences and locale match the source, and PostgreSQL consistency checks passed.",
                    source.system, source.captured
                )?;
                changed.iter().try_for_each(|difference| writeln!(out, "{difference}"))
            }
            Rehearsal::Valkey { source: Dataset { engine, captured, .. }, keys } => writeln!(
                out,
                "Restored `{database}` as captured on {engine} at {captured}{place}. \
                 The checksum of the copy matches, and the server loaded {keys} keys. Their number at the source is unknown, as apps went on writing."
            ),
        }
    }
}

struct Archives<'project> {
    operator: Operator<'project>,
    named: &'project Environment,
    store: &'project Store,
    policy: &'project zirbana::environment::Backups,
    repository: OnceCell<Repository>,
}

impl<'project> Archives<'project> {
    async fn open(run: &Run, document: &'project Document, environment: &Name, host: &'project Host) -> Result<Self, DeploymentError> {
        Self::open_for(run, document, environment, host, Scope::Backup).await
    }

    async fn open_for(run: &Run, document: &'project Document, environment: &Name, host: &'project Host, scope: Scope<'_>) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, environment)?;
        let policy = named.backup.as_ref().ok_or_else(|| Site::from(&named.id).refuse("declares no backup destination"))?;
        let mut operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
        distinct(named, policy, &operator.accounts)?;
        let deletion = policy.deletion.as_ref().map(|deletion| Secret::for_store(&policy.store, Some(&deletion.credential)));
        let credentials = &mut operator.accounts.credentials;
        match (scope, deletion) {
            (Scope::Prune, Some(secret)) => operator.accounts = accounts(secret.supplied(credentials)),
            (_, Some(secret)) if secret.variables().any(|name| credentials.names.contains_key(name.as_ref())) => {
                let variables = std::sync::Arc::make_mut(&mut credentials.names);
                secret.variables().for_each(|name| {
                    variables.remove(name.as_ref());
                });
            }
            _ => {}
        }
        Ok(Self { operator, named, store: &policy.store, policy, repository: OnceCell::new() })
    }

    async fn repository(&self) -> Result<&Repository, DeploymentError> {
        let Self { operator, named, store, .. } = self;
        self.repository.get_or_try_init(async || repository(&operator.document.backend, named.id.name(), store, &operator.accounts).await).await
    }

    async fn deletion(&self) -> Result<Repository, DeploymentError> {
        let policy = self.policy.deletion.as_ref().ok_or_else(|| Site::from(&self.named.id).keys(&["backup", "deletion"]).refuse("deletion needs a credential separate from the archive writer"))?;
        repository_as(&self.operator.document.backend, self.named.id.name(), self.store, Some(&policy.credential), &self.operator.accounts).await
    }

    async fn record(&self, run: &Run, database: &Database, owner: &Address, claim: &Claim) -> Result<Archive, DeploymentError> {
        let operator = &self.operator;
        let state = claim.state();
        let saving = async || {
            let docker = operator.docker(operator.machine_of(&database.instance, &state)?, &state).await?;
            let service = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: run.parallel };
            let (source, file) = capture(service, &database.name).await?;
            Ok((source.captured(), source, file))
        };
        self.save(SubmissionSource::Database { database: database.clone() }, owner, claim, saving).await
    }

    async fn record_data(&self, run: &Run, data: &Data, claim: &Claim) -> Result<Archive, DeploymentError> {
        let operator = &self.operator;
        let state = claim.state();
        let saving = async || {
            let machine = data.machine(&state).ok_or_else(|| data::refused(data.owner(), "has no recorded machine. Apply it before archiving its data"))?;
            let docker = operator.docker(Some(machine), &state).await?;
            data.open(run, &docker, self, &state).await?.capture().await
        };
        let subject = data::subject(&data::archived_owner(&state, data.owner()));
        self.save(SubmissionSource::Data { subject }, data.owner(), claim, saving).await
    }

    async fn save<T: Serialize>(
        &self,
        source: SubmissionSource,
        owner: &Address,
        claim: &Claim,
        capture: impl AsyncFnOnce() -> Result<(Timestamp, T, NamedTempFile), DeploymentError>,
    ) -> Result<Archive, DeploymentError> {
        let (operator, repository) = (&self.operator, self.repository().await?);
        let (subject, state, address) = (source.subject(), claim.state(), &owner.child(Segment::Backup));
        let earlier = state.record(address).and_then(Record::open);
        let settling = earlier.map(|earlier| settle((&operator.document.backend, self.named.id.name()), &operator.accounts, claim, address, earlier));
        OptionFuture::from(settling).await.transpose()?;
        let (captured, description, file) = capture().await?;
        let submission = serde_json::to_value(Submission { source, store: self.store.clone() })?;
        let id = claim.record(address, |held| held.intend(address, Action::Run, Value::Null, submission, claim.begun())).await??;
        let archive =
            repository.save(Capture { subject: &subject, id, captured, is_scheduled: false, description: &description, file: file.path(), retain_until: self.policy.lock.map(lock_end) }).await?;
        let outputs = stored(repository, &archive)?;
        claim.record(address, |held| held.complete(outputs)).await?;
        Ok(archive)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SOURCES]

pub(crate) fn databases<'instances, P: ServicePlacement + 'instances>(instances: impl IntoIterator<Item = &'instances Instance<P>>) -> impl Iterator<Item = (Database, &'instances Share)> {
    instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Some((Database::of(instance, share)?, share))))
}

fn readers<'state>(state: &'state crate::state::Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let server = state.services.address(instance);
    let reads = move |request: &Request<Address>| {
        request.dependencies.contains(&server) && matches!(crate::changes::origin(&request.work), Some(zirbana::reference::Origin::Existing(object)) if object == name)
    };
    state.records.iter().filter(move |(_, record)| record.live().any(&reads)).map(|(address, _)| address)
}

impl Data {
    fn awaiting(&self, state: &crate::state::Snapshot, lost: &lost_machine::Pins) -> bool {
        let writer = match self {
            Self::Bucket { instance, name, writable: false, .. } => state.services.instances.get(instance).and_then(|held| held.ownership.as_ref()?.shares.get(name)),
            Self::Volume(_) | Self::Bucket { writable: true, .. } => None,
        };
        core::iter::once(self.owner()).chain(writer).any(|owner| lost.resources.contains_key(owner))
    }
}

// --- [BACKUP]

pub async fn backup(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>, resource: Option<&Address>) -> Result<Backups, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let state = run.bounded(async || archives.operator.state().await).await?;
    let lost = lost_machine::pins(&state)?;
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let requested = databases(&instances).filter(|(database, _)| resource.is_none() && selected.is_none_or(|selected| selected == database));
    let owners = requested.filter(|(database, _)| !lost.databases.contains_key(database)).map(|(database, share)| (database, [&share.owner]));
    let owners = zirbana::errors::grouped::<_, _, BTreeSet<_>>(owners);
    let data = data::subjects(&instances, archives.named.volumes.iter().map(|volume| (&volume.id).into()))
        .filter(|data| selected.is_none() && resource.is_none_or(|address| data.owner() == address) && data.covered(&state) && !data.awaiting(&state, &lost))
        .collect::<BTreeSet<_>>();
    let uncovered = || DeploymentError::from(Site::from(&archives.named.id).key("backup").refuse("covers no data on a machine"));
    (!owners.is_empty() || !data.is_empty()).ok_or_else(|| match (selected, resource) {
        (Some(database), _) if lost.databases.contains_key(database) =>
            DeploymentError::Destination { name: database.to_string(), reason: "restore it on the replacement machine before archiving it".to_owned() },
        (_, Some(resource)) if lost.resources.contains_key(resource) => data::refused(resource, "restore it on the replacement machine before archiving it"),
        (Some(database), _) => database.unmanaged(),
        (_, Some(resource)) => data::refused(resource, "choose a declared volume or self-hosted bucket"),
        _ => uncovered(),
    })?;
    run.bounded(async || check_lock(archives.repository().await?, archives.policy).await).await?;
    let excluded = match (selected, resource) {
        (None, None) => Coverage::of(&instances, archives.named, Some(&state)).excluded,
        _ => BTreeSet::new(),
    };
    let servers = owners.keys().map(|database| state.services.address(&database.instance)).chain(data.iter().filter_map(|entry| entry.server(&state)));
    let scope = zirbana_state::Scope::write(owners.values().flatten().copied().chain(data.iter().map(Data::owner))).reading(servers.map(|address| claimed(&address)));
    let saving = archives.operator.claimed(run, scope, format!("backup create {environment}"), async |claim| {
        let current = claim.state();
        service_restore::ensure_idle(&current)?;
        data::ensure_idle(&current)?;
        let pending = lost_machine::pins(&current)?;
        (owners.keys().all(|database| !pending.databases.contains_key(database)) && data.iter().all(|entry| entry.covered(&current) && !entry.awaiting(&current, &pending)))
            .ok_or_else(|| Site::from(&archives.named.id).key("backup").refuse("the affected data changed while waiting for its archive. Review the replacement and retry"))?;
        let save = async |database: &Database| {
            let owner = owners.get(database).and_then(BTreeSet::first).copied().ok_or_else(|| database.unmanaged())?;
            archives.record(run, database, owner, claim).await
        };
        let resources = data.iter().map(|entry| (entry, archives.record_data(run, entry, claim)));
        Ok(Backups { excluded, ..each(run, owners.keys(), save, resources).await? })
    });
    saving.await
}

async fn each<'source>(
    run: &Run,
    databases: impl IntoIterator<Item = &'source Database>,
    work: impl AsyncFn(&Database) -> Result<Archive, DeploymentError>,
    resources: impl IntoIterator<Item = (&'source Data, impl Future<Output = Result<Archive, DeploymentError>>)>,
) -> Result<Backups, DeploymentError> {
    let attributed = async |database: &Database| {
        let done = DeploymentError::contained(run.bounded(async || work(database).await).await)?;
        Ok::<_, DeploymentError>(done.map_err(|source| Failure::new(database.subject(), source)))
    };
    let databases = databases.into_iter().collect::<Vec<_>>();
    let servers = stream::iter(databases.chunk_by(|one, other| one.instance == other.instance));
    let working = servers.map(async |server| stream::iter(server).then(async |database| attributed(database).await).try_collect::<Vec<_>>().await);
    let saving = stream::iter(resources).map(async |(data, capture)| {
        let done = DeploymentError::contained(run.bounded(async || capture.await).await)?;
        Ok::<_, DeploymentError>(done.map_err(|source| Failure::new(data.subject(), source)))
    });
    let unlimited = run.unlimited();
    let capturing = unlimited.bounded(async || working.buffered(run.parallel.get()).try_collect::<Vec<_>>().await);
    let (groups, copies) = tokio::join!(capturing, saving.buffered(run.parallel.get()).try_collect::<Vec<_>>());
    let (groups, copies) = both(groups, copies)?;
    let (archives, failures) = groups.into_iter().flatten().chain(copies).partition_result();
    Ok(Backups { archives, failures, ..Backups::default() })
}

pub(crate) async fn settle((backend, environment): (&Name, &Name), accounts: &Accounts, claim: &Claim, address: &Address, request: &Request<Address>) -> Result<Option<Outputs>, DeploymentError> {
    let submission = request.receipt.as_ref().ok_or_else(|| refused(address, "has no recorded destination"))?;
    let Submission { source, store } = serde_path_to_error::deserialize(submission)?;
    let (subject, id) = (source.subject(), request.id);
    let asking = async {
        let storage = repository(backend, environment, &store, accounts).await?;
        let found = storage.find(&subject, id).await?;
        Ok::<_, DeploymentError>(found.map(|archive| stored(&storage, &archive)).transpose()?)
    };
    let unanswered = |error: DeploymentError| error.during(format!("ask {store} for an earlier archive. If that store is gone, `state settle {environment} {id} --absent` closes its request"));
    let outputs = asking.await.map_err(unanswered)?;
    let settling = claim.record(address, |held| match &outputs {
        Some(outputs) => held.complete(outputs.clone()),
        None => held.reject(format!("{store} holds no archive of it")),
    });
    settling.await?;
    Ok(outputs)
}

fn stored(storage: &Repository, archive: &Archive) -> Result<Outputs, serde_json::Error> {
    Outputs::default().with("archive", &storage.key(&archive.subject, archive.id))?.with("version", &archive.version)
}

pub async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Database>, resource: Option<&Address>, versions: bool) -> Result<Backups, DeploymentError> {
    let destination = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let subject = match resource {
            Some(owner) => {
                let state = destination.operator.state().await?;
                data::owns_archive(&state, owner).ok_or_else(|| data::refused(owner, "another resource owns its archive history"))?;
                Some(data::subject(&data::archived_owner(&state, owner)))
            }
            None => selected.map(Database::subject),
        };
        let repository = destination.repository().await?;
        let (archives, unread) = if versions { repository.versions(subject.as_ref(), run.parallel).await? } else { repository.list(subject.as_ref(), run.parallel).await? };
        Ok(Backups { archives, unread, ..Backups::default() })
    })
    .await
}

fn accounts(credentials: Option<BTreeMap<String, String>>) -> Accounts {
    let ambient = credentials.is_none();
    Secrets::new(credentials.into_iter().flatten().map(|(name, value)| (name, value.into())).collect(), ambient).accounts()
}

async fn repository(backend: &Name, environment: &Name, store: &Store, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    repository_as(backend, environment, store, store.credential_scope(), accounts).await
}

async fn repository_as(backend: &Name, environment: &Name, store: &Store, credential: Option<&VariableName>, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    let archives = accounts.open_as(store, credential).await?.archives.ok_or_else(|| AccountError::Unavailable { target: store.to_string(), missing: "files, so it holds no archives" })?;
    Ok(Repository::new(archives, format!("{backend}/{environment}/backups/"), ArchiveFormat { content_type: "application/octet-stream", metadata_name: "snapshot" }))
}

pub(crate) async fn preflight(backend: &Name, named: &Environment, accounts: &Accounts) -> Result<(), DeploymentError> {
    let checking = named.backup.as_ref().filter(|policy| policy.lock.is_some() || policy.schedule.is_some()).map(async |policy| {
        distinct(named, policy, accounts)?;
        let writer = async {
            let storage = repository(backend, named.id.name(), &policy.store, accounts).await?;
            check_lock(&storage, policy).await
        };
        let deletion = policy.deletion.as_ref().filter(|deletion| deletion.on.is_some()).map(|deletion| repository_as(backend, named.id.name(), &policy.store, Some(&deletion.credential), accounts));
        let (writer, deletion) = tokio::join!(Box::pin(writer), OptionFuture::from(deletion));
        both(writer, deletion.transpose()).map(drop)
    });
    OptionFuture::from(checking).await.transpose().map(drop)
}

fn distinct(named: &Environment, policy: &zirbana::environment::Backups, accounts: &Accounts) -> Result<(), DeploymentError> {
    let shared = policy.deletion.as_ref().is_some_and(|deletion| Secret::from(&policy.store).shares_login(&accounts.credentials, &deletion.credential));
    (!shared).ok_or_else(|| Site::from(&named.id).keys(&["backup", "deletion", "credential"]).refuse("the archive writer and deletion worker use the same login").into())
}

async fn check_lock(repository: &Repository, policy: &zirbana::environment::Backups) -> Result<(), DeploymentError> {
    let supported = match policy.lock {
        Some(_) => repository.has_object_lock().await?,
        None => true,
    };
    supported.then_some(()).ok_or_else(|| DeploymentError::Destination { name: policy.store.to_string(), reason: "it must have Object Lock enabled before an archive can be locked".to_owned() })
}

fn lock_end(period: zirbana::quantities::Duration) -> Timestamp { Timestamp::now().checked_add(core::time::Duration::from(period)).unwrap_or(Timestamp::MAX) }

// --- [RESERVATIONS]

fn rehearsal_scope() -> zirbana_state::Scope { zirbana_state::Scope::default().reading([Address::from(Segment::Backup)]) }

async fn reserve<'archive>(archives: impl IntoIterator<Item = &'archive Archive>, claim: &Claim, repository: &Repository, request: Uuid, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    reservations(archives, claim, bound, async |archive| {
        repository.reserve_subject(&archive.subject, request).await?;
        claim.admit().await?;
        Ok(repository.reserve(archive, request).await?)
    })
    .await
}

async fn release<'archive>(archives: impl IntoIterator<Item = &'archive Archive>, claim: &Claim, repository: &Repository, request: Uuid, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    reservations(archives, claim, bound, async |archive| Ok(repository.release(&archive.subject, request).await?)).await
}

async fn reservations<'archive>(
    archives: impl IntoIterator<Item = &'archive Archive>,
    claim: &Claim,
    bound: NonZero<usize>,
    change: impl AsyncFn(&'archive Archive) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let changes = stream::iter(archives).map(async |archive| {
        claim.admit().await?;
        change(archive).await
    });
    DeploymentError::all(changes.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
}

// --- [RECOVERY]

pub async fn verify(run: &Run, document: &Document, environment: &Name, host: &Host, database: &Database, archive: ArchiveId, machine: Option<&Name>) -> Result<Recovery, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let operator = &archives.operator;
    let repository = run.bounded(async || archives.repository().await).await?;
    let testing = run.bounded(async || {
        let finding = archive.find(repository, database.subject(), || DeploymentError::NoArchive(database.clone()));
        let connecting = async {
            let state = OptionFuture::from(machine.map(|_| operator.state())).await.transpose()?.unwrap_or_default();
            operator.docker(machine, &state).await
        };
        let (found, connected) = tokio::join!(finding, connecting);
        let (found, docker) = both(found, connected)?;
        let source = found.read_description::<Source>()?;
        let file = NamedTempFile::new()?;
        repository.open(&found, file.reopen()?).await?;
        let rehearsal = restore(&docker, source, &file, &operator.registry()?).await?;
        Ok::<_, DeploymentError>((found, rehearsal))
    });
    let (found, rehearsal) = testing.await?;
    operator
        .claimed(run, rehearsal_scope(), format_args!("backup test {database}"), async |claim| {
            run.bounded(async || {
                claim.admit().await?;
                Ok(repository.rehearsed(&found).await?)
            })
            .await
        })
        .await?;
    Ok(Recovery { database: database.clone(), archive: Some(found.id), version: found.version, machine: machine.cloned(), rehearsal })
}

pub async fn recover(run: &Run, document: &Document, target: &Target, host: &Host, request: &Address) -> Result<Recovery, DeploymentError> {
    let environment = target.environment(document)?;
    let operator = Operator::connecting(run, document, environment, host).access(run).await?;
    run.bounded(async || {
        let state = operator.state().await?;
        let database = match environment {
            None => selected(document, &crate::plan::local_resources(document, &state.native())?.instances, request),
            Some(named) => selected(document, &placement(document, named, &state.native())?.resources.instances, request),
        }?;
        let read = async |held: &crate::state::Snapshot| {
            let machine = operator.machine_of(&database.instance, held)?;
            let docker = operator.docker(machine, held).await?;
            let (source, file) = capture(ServiceTarget { docker: &docker, project: &operator.project, stored: held.services.stored(&database.instance)?, bound: run.parallel }, &database.name).await?;
            Ok::<_, DeploymentError>((source, file, machine.cloned(), docker))
        };
        let (source, file, machine, docker) = match environment {
            Some(_) => {
                let scope = zirbana_state::Scope::default().reading([claimed(&state.services.address(&database.instance))]);
                operator.claimed(run, scope, format_args!("backup test {request}"), async |claim| read(&claim.state()).await).await?
            }
            None => read(&state).await?,
        };
        let rehearsal = restore(&docker, source, &file, &operator.registry()?).await?;
        Ok(Recovery { database, archive: None, version: None, machine, rehearsal })
    })
    .await
}

fn selected<P: ServicePlacement>(document: &Document, instances: &[Instance<P>], request: &Address) -> Result<Database, DeploymentError> {
    let missing = || DeploymentError::Destination { name: request.to_string(), reason: "choose a deployed `postgres()` or `kv()` of an app".to_owned() };
    let [Segment::App(app), Segment::Database(key) | Segment::Kv(key)] = request.segments() else { return Err(missing()) };
    let app = document.apps.iter().find(|declared| declared.id.name() == app).ok_or_else(missing)?;
    match Bindings::new(instances).get(app, key)?.ok_or_else(missing)? {
        Binding::Service(binding) =>
            Database::of(binding.instance, binding.share).ok_or_else(|| Database { instance: binding.instance.name().clone(), name: binding.share.object().to_owned() }.unmanaged()),
        Binding::Process(_) => Err(missing()),
    }
}

// --- [SNAPSHOTS]

const fn key_value(engine: ServiceEngine) -> Option<Engine> {
    match engine {
        ServiceEngine::Redis => Some(Engine::Redis),
        ServiceEngine::Valkey => Some(Engine::Valkey),
        _ => None,
    }
}

async fn capture(target: ServiceTarget<'_>, database: &str) -> Result<(Source, NamedTempFile), DeploymentError> {
    let file = NamedTempFile::new()?;
    let mut archive = tokio::fs::File::from_std(file.reopen()?);
    let source = match target.stored.ownership()?.engine {
        ServiceEngine::Postgres => Source::Postgres(Box::pin(target.postgres()?.dump(database, &mut archive)).await?),
        ServiceEngine::Valkey => Source::Valkey(valkey::copy(target, Engine::Valkey, &mut archive).await?),
        ServiceEngine::Redis => Source::Valkey(valkey::copy(target, Engine::Redis, &mut archive).await?),
        engine => return Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("no backup covers what {engine} holds") }),
    };
    archive.flush().await?;
    source.portable()?;
    Ok((source, file))
}

async fn restore(docker: &Docker, source: Source, file: &NamedTempFile, registry: &Client) -> Result<Rehearsal, DeploymentError> {
    let (reference, platform, file) = (source.portable()?, docker.daemon().await?.platform, tokio::fs::File::from_std(file.reopen()?));
    let image = match docker.image(&reference.to_string(), Some(&platform)).await? {
        Some(found) => found,
        None => docker.acquire(&registry.resolve(&reference).await?.0, Some(&platform)).await?,
    };
    let image: &str = image.id.as_ref();
    Ok(match source {
        Source::Postgres(source) => Rehearsal::Postgres { restored: Box::pin(rehearse(docker, &NAMESPACE, image, &source, file)).await?, source },
        Source::Valkey(source) => Rehearsal::Valkey { keys: Box::pin(source.rehearse(docker, &NAMESPACE, image, file)).await?, source },
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use data::{DataRestoration, DataRestored};
pub use pruning::{Expired, Pruned};
