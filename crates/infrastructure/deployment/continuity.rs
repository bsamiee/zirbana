use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::DeserializeFromStr;
use tempfile::NamedTempFile;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_backup::{Archive, Capture, Expiry, Extent, Hold, Listing, Repository, RepositoryError, Subject, Unread, Versions};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::docker::Cleared;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use self::data::{Contents, Data, Declared, declared, sources};
use crate::DeploymentError;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::definition::target::placement;
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::{Claim, Snapshot, claimed};

// --- [MODULES] -------------------------------------------------------------------------

pub mod copies;
pub mod data;
pub mod loading;
pub(crate) mod lost_machine;
pub(crate) mod pruning;
pub mod recovery;
pub mod rehearsal;
pub mod removal;
pub(crate) mod replacement;
pub mod restoration;
pub(crate) mod sanitized;
pub(crate) mod schedule;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Selector {
    Database(Database),
    Resource(Address),
}

impl Selector {
    pub(crate) fn selects(&self, data: &Data) -> bool {
        match self {
            Self::Database(database) => data.database() == Some(database),
            Self::Resource(address) => data.owner() == Some(address),
        }
    }
}

impl From<&Data> for Selector {
    fn from(data: &Data) -> Self {
        match data {
            Data::Database(database) => Self::Database(database.clone()),
            Data::Keys { instance, .. } => Self::Database(Database { instance: instance.clone(), name: Database::KEY_VALUE.to_owned() }),
            Data::Bucket { owner, .. } | Data::Volume(owner) => Self::Resource(owner.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "Archive UUID, UUID@VERSION or latest")]
pub enum ArchiveId {
    Exact {
        id: Uuid,
        version: Option<String>,
    },
    #[default]
    Latest,
}

impl FromStr for ArchiveId {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match (text, text.split_once('@')) {
            ("latest", _) => Ok(Self::Latest),
            (_, Some((_, ""))) => Err("expected an archive version after @"),
            (_, versioned) => {
                let (id, version) = versioned.map_or((text, None), |(id, version)| (id, Some(version.to_owned())));
                id.parse().map(|id| Self::Exact { id, version }).map_err(|_| "expected an archive UUID, UUID@VERSION or latest")
            }
        }
    }
}

impl ArchiveId {
    pub(super) fn matches(&self, archive: Uuid, revision: Option<&str>) -> bool {
        match self {
            Self::Latest => true,
            Self::Exact { id, version } => *id == archive && (version.is_none() || revision.is_none() || version.as_deref() == revision),
        }
    }

    async fn find(&self, repository: &Repository, subject: Subject, missing: impl FnOnce() -> DeploymentError) -> Result<Archive, DeploymentError> {
        match self {
            Self::Exact { id, version } => Ok(repository.find(&subject, *id, version.as_deref()).await?.ok_or_else(|| RepositoryError::Missing { subject, id: *id })?),
            Self::Latest => latest(repository, &subject).await?.ok_or_else(missing),
        }
    }
}

fn archive_id(id: Uuid, version: Option<&str>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{id}")?;
        version.into_iter().try_for_each(|version| write!(out, "@{version}"))
    })
}

// --- [COVERAGE]

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Coverage {
    pub databases: BTreeSet<Database>,
    pub resources: BTreeSet<Address>,
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, JsonSchema)]
#[display("{resource} on {instance} ({reason})")]
pub struct Exclusion {
    pub resource: Address,
    pub instance: Name,
    pub reason: ExclusionReason,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, JsonSchema)]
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
    #[display("a server this environment does not run")]
    Endpoint,
}

impl Coverage {
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: Option<&Snapshot>) -> Self {
        let hosted = instances.iter().flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| {
                let reason = match &share.kind {
                    ShareKind::Database { .. } if instance.placed.provider().is_some() => ExclusionReason::HostedPostgres,
                    ShareKind::Bucket(_) if instance.placed.engine().is_none() => ExclusionReason::ObjectStorage,
                    _ => return None,
                };
                Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
            })
        });
        let (covered, unavailable): (Vec<_>, Vec<_>) = declared(instances, volumes(named)).partition_map(|Declared { data, owner, .. }| match state.filter(|state| !data.covered(state)) {
            None => Either::Left((data, owner)),
            Some(state) => {
                let instance = data.machine(state).unwrap_or_else(|_| named.id.name()).clone();
                let reason = if matches!(data, Data::Volume(_)) && data::owns_archive(state, &owner) { ExclusionReason::RetainedService } else { ExclusionReason::Occupied };
                Either::Right(Exclusion { resource: owner, instance, reason })
            }
        });
        let owners = covered.iter().map(|(_, owner)| owner.clone()).collect::<BTreeSet<_>>();
        let (databases, resources) = covered.into_iter().partition_map(|(data, owner)| match data {
            Data::Database(database) => Either::Left(database),
            Data::Keys { instance, .. } => Either::Left(Database { instance, name: Database::KEY_VALUE.to_owned() }),
            Data::Bucket { .. } | Data::Volume(_) => Either::Right(owner),
        });
        let Some(state) = state else { return Self { databases, resources, excluded: hosted.collect() } };
        let is_uncovered = |owner: &Address| !owners.contains(owner);
        let retained = state.services.instances.iter().filter(|(_, held)| held.keeps_data());
        let mounted = retained.clone().flat_map(|(name, held)| {
            let volume = held.volume.as_deref().and_then(|volume| state.volumes.owner(volume)).cloned();
            core::iter::once(held.address(name)).chain(volume)
        });
        let managed = instances.iter().filter_map(|instance| instance.volume.as_ref().map(Address::from)).chain(mounted).chain(unavailable.iter().map(|entry| entry.resource.clone()));
        let managed = managed.collect::<BTreeSet<_>>();
        let services = retained
            .flat_map(|(name, held)| held.data(name).into_iter().filter(is_uncovered).map(move |resource| Exclusion { resource, instance: name.clone(), reason: ExclusionReason::RetainedService }));
        let volumes = state.volumes.0.keys().map(|point| &point.replica).filter(|replica| is_uncovered(&replica.owner) && !managed.contains(&replica.owner));
        let volumes = volumes.filter_map(|replica| Some(Exclusion { resource: replica.owner.clone(), instance: replica.machine.clone()?, reason: ExclusionReason::RetainedVolume }));
        let excluded = hosted.chain(services).chain(volumes).collect::<BTreeSet<_>>();
        Self { databases, resources, excluded: excluded.into_iter().chain(unavailable).collect() }
    }

    pub(crate) const fn is_empty(&self) -> bool { self.databases.is_empty() && self.resources.is_empty() }
}

// --- [REPORTS]

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Backups {
    pub archives: Vec<Archive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cleared: BTreeMap<Address, Vec<Cleared>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Failure {
    pub subject: Subject,
    pub reason: String,
}

impl Backups {
    pub fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let incomplete = (!self.failures.is_empty()).then_some(DeploymentError::IncompleteBackup);
        incomplete.into_iter().chain(self.unread.into_iter().map(|unread| DeploymentError::Unread(Box::new(unread))))
    }
}

impl fmt::Display for Backups {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.archives.iter().try_for_each(|Archive { subject, id, version, captured, expiry, bytes, hold, .. }| {
            write!(out, "{subject}  {}  {captured}  {}  ", archive_id(*id, version.as_deref()), bytesize::ByteSize(*bytes))?;
            match expiry {
                Expiry::Scheduled => out.write_str("scheduled"),
                Expiry::Never => out.write_str("on request"),
                Expiry::At(end) => write!(out, "former contents until {end}"),
            }?;
            match hold {
                Some(Hold::Until(until)) => writeln!(out, "  held until {until}"),
                Some(Hold::Indefinite) => writeln!(out, "  held"),
                None => writeln!(out),
            }
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}", DeploymentError::Unread(Box::new(unread.clone()))))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}: {}", failure.subject, failure.reason))?;
        self.cleared.iter().flat_map(|(owner, cleared)| cleared.iter().map(move |cleared| (owner, cleared))).try_for_each(|(owner, cleared)| writeln!(out, "{owner}: {cleared}"))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))
    }
}

// --- [ACCESS]

#[derive(Debug, Clone, Copy, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Folder {
    Backups,
    Sanitized,
}

#[derive(Serialize, Deserialize)]
struct Submission {
    subject: Subject,
    store: Store,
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
        let named = crate::definition::target::environment(document, environment)?;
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

    async fn sanitized(&self) -> Result<Repository, DeploymentError> {
        let Self { operator, named, store, .. } = self;
        repository_as(&operator.document.backend, named.id.name(), Folder::Sanitized, store, store.credential_scope(), &operator.accounts).await
    }

    async fn deletion(&self, folder: Folder) -> Result<Repository, DeploymentError> {
        let policy = self.policy.deletion.as_ref().ok_or_else(|| Site::from(&self.named.id).keys(&["backup", "deletion"]).refuse("deletion needs a credential separate from the archive writer"))?;
        repository_as(&self.operator.document.backend, self.named.id.name(), folder, self.store, Some(&policy.credential), &self.operator.accounts).await
    }

    async fn read(&self, data: &Data, archive: &Archive) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let contents = archive.read_description::<Contents>()?;
        contents.require(data)?;
        Ok((contents, self.repository().await?.download(archive, NamedTempFile::new()?).await?))
    }

    async fn record(&self, run: &Run, (data, owner): (&Data, &Address), claim: &Claim) -> Result<Archive, DeploymentError> {
        let Self { operator, named, store, policy, .. } = self;
        let (repository, state, address) = (self.repository().await?, claim.state(), &owner.child(Segment::Backup));
        let earlier = state.record(address).and_then(Record::open);
        OptionFuture::from(earlier.map(|earlier| settle((&operator.document.backend, named.id.name()), &operator.accounts, claim, address, earlier))).await.transpose()?;
        let docker = data.docker(operator, &state).await?;
        let captured = data.open(&docker, &operator.project, &state, run.parallel).await?.capture(|_| false, drop).await?;
        let subject = data.subject(&state);
        let submission = serde_json::to_value(Submission { subject: subject.clone(), store: (*store).clone() })?;
        let id = claim.record(address, |record| record.intend(address, Action::Run, Value::Null, submission, claim.begun())).await??;
        let capture =
            Capture { subject: &subject, id, captured: captured.at, expiry: Expiry::Never, description: &captured.contents, file: captured.file.path(), retain_until: policy.lock.map(lock_end), .. };
        let archive = repository.save(capture).await?;
        let outputs = stored(repository, &archive)?;
        claim.record(address, |record| record.complete(outputs)).await?;
        Ok(archive)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn refused(subject: impl fmt::Display, reason: impl fmt::Display) -> DeploymentError { DeploymentError::Destination { name: subject.to_string(), reason: reason.to_string() } }

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> { recovery::ensure_idle(state) }

// --- [SOURCES]

fn volumes(named: &Environment) -> impl Iterator<Item = Address> { named.volumes.iter().map(|volume| Address::from(&volume.id)) }

pub(crate) fn databases<'instances, P: ServicePlacement + 'instances>(instances: impl IntoIterator<Item = &'instances Instance<P>>) -> impl Iterator<Item = (Database, &'instances Share)> {
    instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Some((Database::of(instance, share)?, share))))
}

fn readers<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let server = state.services.address(instance);
    let reads = move |request: &Request<Address>| request.dependencies.contains(&server) && matches!(crate::changes::origin(&request.work), Some(Origin::Existing(object)) if object == name);
    state.records.iter().filter(move |(_, record)| record.live().any(&reads)).map(|(address, _)| address)
}

// --- [BACKUP]

pub async fn backup(run: &Run, document: &Document, environment: &Name, host: &Host, selector: Option<&Selector>) -> Result<Backups, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let state = run.bounded(async || archives.operator.state().await).await?;
    let lost = lost_machine::pins(&state)?;
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let selected = sources(declared(&instances, volumes(archives.named))).into_iter().filter(|(data, _)| selector.is_none_or(|selector| selector.selects(data)));
    let (awaiting, data): (Vec<_>, BTreeMap<_, _>) = selected.partition_map(|(data, owners)| if lost.awaits(&data) { Either::Left(data) } else { Either::Right((data, owners)) });
    let data = data.into_iter().filter(|(data, _)| data.covered(&state)).collect::<BTreeMap<_, _>>();
    (!data.is_empty()).ok_or_else(|| match (selector, awaiting.first()) {
        (_, Some(lost)) => refused(lost, "restore it on the replacement machine before archiving it"),
        (Some(Selector::Database(database)), None) => database.unmanaged(),
        (Some(Selector::Resource(resource)), None) => refused(resource, "choose a declared volume or self-hosted bucket"),
        (None, None) => Site::from(&archives.named.id).key("backup").refuse("covers no data on a machine").into(),
    })?;
    run.bounded(async || check_lock(archives.repository().await?, archives.policy).await).await?;
    let excluded = selector.map_or_else(|| Coverage::of(&instances, archives.named, Some(&state)).excluded, |_| BTreeSet::new());
    let servers = data.keys().filter_map(|data| data.server(&state)).collect::<BTreeSet<_>>();
    let scope = zirbana_state::Scope::write(data.values().flatten()).reading(servers.iter().map(claimed));
    let saving = archives.operator.claimed(run, scope, format!("backup create {environment}"), async |claim| {
        let current = claim.state();
        ensure_idle(&current)?;
        let pending = lost_machine::pins(&current)?;
        data.keys()
            .all(|data| data.covered(&current) && !pending.awaits(data))
            .ok_or_else(|| Site::from(&archives.named.id).key("backup").refuse("the affected data changed while waiting for its archive. Review the replacement and retry"))?;
        let sources = data.iter().filter_map(|(data, owners)| Some((data, data.subject(&current), owners.first()?))).collect::<Vec<_>>();
        let work = async |(source, _, owner): &(&Data, Subject, &Address)| archives.record(run, (source, owner), claim).await;
        Ok(Backups { excluded, ..each(run, sources.iter().map(|source| (source.0, &source.1, source)), work).await? })
    });
    saving.await
}

async fn each<'source, Source: 'source>(
    run: &Run,
    sources: impl IntoIterator<Item = (&'source Data, &'source Subject, &'source Source)>,
    work: impl AsyncFn(&'source Source) -> Result<Archive, DeploymentError>,
) -> Result<Backups, DeploymentError> {
    let attributed = async |subject: &Subject, source: &'source Source| {
        let done = DeploymentError::contained(run.bounded(async || work(source).await).await)?;
        Ok::<_, DeploymentError>(done.map_err(|error| Failure { subject: subject.clone(), reason: std::error::Report::new(error).to_string() }))
    };
    let sources = sources.into_iter().collect::<Vec<_>>();
    let servers = sources.chunk_by(|(one, ..), (other, ..)| one.database().zip(other.database()).is_some_and(|(one, other)| one.instance == other.instance));
    let working = stream::iter(servers).map(async |server| stream::iter(server).then(async |(_, subject, source)| attributed(subject, source).await).try_collect::<Vec<_>>().await);
    let done = run.unlimited().bounded(async || working.buffered(run.parallel.get()).try_collect::<Vec<_>>().await).await?;
    let (archives, failures) = done.into_iter().flatten().partition_result();
    Ok(Backups { archives, failures, ..Backups::default() })
}

pub(crate) async fn settle((backend, environment): (&Name, &Name), accounts: &Accounts, claim: &Claim, address: &Address, request: &Request<Address>) -> Result<Option<Outputs>, DeploymentError> {
    let submission = request.receipt.as_ref().ok_or_else(|| refused(address, "has no recorded destination"))?;
    let Submission { subject, store } = serde_path_to_error::deserialize(submission)?;
    let id = request.id;
    let asking = async {
        let storage = repository(backend, environment, &store, accounts).await?;
        let found = storage.find(&subject, id, None).await?;
        Ok::<_, DeploymentError>(found.map(|archive| stored(&storage, &archive)).transpose()?)
    };
    let unanswered = |error: DeploymentError| error.during(format!("ask {store} for an earlier archive. If that store is gone, `state settle {environment} {id} --absent` closes its request"));
    let outputs = asking.await.map_err(unanswered)?;
    let settling = claim.record(address, |record| match &outputs {
        Some(outputs) => record.complete(outputs.clone()),
        None => record.reject(format!("{store} holds no archive of it")),
    });
    settling.await?;
    Ok(outputs)
}

fn stored(storage: &Repository, archive: &Archive) -> Result<Outputs, serde_json::Error> {
    Outputs::default().with("archive", &storage.key(&archive.subject, archive.id))?.with("version", &archive.version)
}

// --- [REPOSITORIES]

pub async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, selector: Option<&Selector>, versions: Versions) -> Result<Backups, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let subject = match selector {
            None => None,
            Some(Selector::Database(database)) => Some(database.subject()),
            Some(Selector::Resource(owner)) => {
                let state = archives.operator.state().await?;
                data::owns_archive(&state, owner).ok_or_else(|| refused(owner, "another resource owns its archive history"))?;
                Some(data::archived_subject(&state, owner))
            }
        };
        let Listing { archives, unread } = archives.repository().await?.list(subject.as_ref(), versions, run.parallel).await?;
        Ok(Backups { archives, unread, ..Backups::default() })
    })
    .await
}

async fn latest(repository: &Repository, subject: &Subject) -> Result<Option<Archive>, DeploymentError> {
    let listing = repository.list(Some(subject), Versions::Current, NonZero::<usize>::MIN).await?;
    Ok(listing.latest(|archive| !matches!(archive.expiry, Expiry::At(_)))?)
}

fn accounts(credentials: Option<BTreeMap<String, String>>) -> Accounts {
    let ambient = credentials.is_none();
    Secrets::new(credentials.into_iter().flatten().map(|(name, value)| (name, value.into())).collect(), ambient).accounts()
}

async fn repository(backend: &Name, environment: &Name, store: &Store, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    repository_as(backend, environment, Folder::Backups, store, store.credential_scope(), accounts).await
}

async fn repository_as(backend: &Name, environment: &Name, folder: Folder, store: &Store, credential: Option<&VariableName>, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    let archives = accounts.archive_store(store, credential).await?.ok_or_else(|| AccountError::Unavailable { target: store.to_string(), missing: "files, so it holds no archives" })?;
    Ok(Repository::new(archives, format!("{backend}/{environment}/{folder}/")))
}

pub(crate) async fn preflight(backend: &Name, named: &Environment, accounts: &Accounts) -> Result<(), DeploymentError> {
    let checking = named.backup.as_ref().filter(|policy| policy.lock.is_some() || policy.schedule.or(policy.sanitized).is_some()).map(async |policy| {
        distinct(named, policy, accounts)?;
        let writer = async {
            let storage = repository(backend, named.id.name(), &policy.store, accounts).await?;
            check_lock(&storage, policy).await
        };
        let deletion = policy
            .deletion
            .as_ref()
            .filter(|deletion| deletion.on.is_some())
            .map(|deletion| repository_as(backend, named.id.name(), Folder::Backups, &policy.store, Some(&deletion.credential), accounts));
        let (writer, deletion) = tokio::join!(Box::pin(writer), OptionFuture::from(deletion));
        both(writer, deletion.transpose()).map(drop)
    });
    OptionFuture::from(checking).await.transpose().map(drop)
}

fn distinct(named: &Environment, policy: &zirbana::environment::Backups, accounts: &Accounts) -> Result<(), DeploymentError> {
    let is_shared = policy.deletion.as_ref().is_some_and(|deletion| Secret::from(&policy.store).shares_login(&accounts.credentials, &deletion.credential));
    (!is_shared).ok_or_else(|| Site::from(&named.id).keys(&["backup", "deletion", "credential"]).refuse("the archive writer and deletion worker use the same login").into())
}

async fn check_lock(repository: &Repository, policy: &zirbana::environment::Backups) -> Result<(), DeploymentError> {
    let is_supported = match policy.lock {
        Some(_) => repository.has_object_lock().await?,
        None => true,
    };
    is_supported.ok_or_else(|| refused(&policy.store, "it must have Object Lock enabled before an archive can be locked"))
}

fn lock_end(period: zirbana::quantities::Duration) -> Timestamp { Timestamp::now().checked_add(core::time::Duration::from(period)).unwrap_or(Timestamp::MAX) }

// --- [RESERVATIONS]

async fn reserve<'archive>(archives: impl IntoIterator<Item = &'archive Archive>, claim: &Claim, repository: &Repository, request: Uuid, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    reservations(archives, claim, bound, async |archive| Ok(repository.reserve(archive, request, Extent::Subject).await?)).await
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use data::Database;
pub use pruning::{Expired, Pruned};
