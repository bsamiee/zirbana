use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::{Name, VariableName};
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_backup::{Archive, Expiry, Extent, Hold, Listing, Problem, Repository, RepositoryError, Selection, Subject, Unread, Versions};
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_postgres::backup;
use zirbana_postgres::docker::Cleared;
use zirbana_registry::PinnedImage;
use zirbana_state::Scope;

use self::data::{Contents, declared};
use self::server_copies::RemovedCopy;
use self::sources::{ArchiveSource, Archiver, Sources};
use crate::accounts::credentials::Secret;
use crate::accounts::{Accounts, Secrets};
use crate::definition::disclosure::Withheld;
use crate::errors::both;
use crate::errors::class::classed;
use crate::operator::{Claimed, Context, Operator, Review};
use crate::state::archives::is_declared;
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Selector};
use crate::state::work::duties::{ArchiveFolder, ArchiveStore, RetentionPolicy};
use crate::state::work::{self, Work};
use crate::state::{Snapshot, claimed, environment_address, sealed};
use crate::{Classified, DeploymentError, FailureClass, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod archiving;
pub(crate) mod branches;
pub mod copies;
pub mod data;
pub mod failover;
pub mod loading;
pub(crate) mod lost_machine;
pub(crate) mod pruning;
pub(crate) mod recoverability;
pub mod recovery;
pub mod rehearsal;
pub mod removal;
pub(crate) mod sanitized;
pub(crate) mod schedule;
pub mod server_copies;
pub(crate) mod shared;
pub(crate) mod sources;
pub(crate) mod writers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

impl Selector {
    pub(crate) fn selects(&self, data: &Data) -> bool { *self == Self::from(data) }

    fn stored(self, state: &Snapshot) -> Result<Self, DeploymentError> {
        match &self {
            Self::Resource(address) if matches!(address.kind(), Kind::Database | Kind::Kv) => {
                let (instance, object) = state.services.home(address).ok_or_else(|| DeploymentError::refused(address, "has no data on a server of the environment yet"))?;
                let instance = instance.clone().into();
                Ok(Self::Database(if address.kind() == Kind::Kv { Database::key_value(instance) } else { Database { instance, name: object.to_owned() } }))
            }
            Self::Resource(owner) if !data::owns_archive(state, owner) => Err(DeploymentError::refused(owner, "another resource owns its archive history")),
            Self::Resource(_) | Self::Database(_) => Ok(self),
        }
    }

    fn within(self, folder: ArchiveFolder, state: &Snapshot) -> Result<ArchivedData, DeploymentError> {
        if folder != ArchiveFolder::Sanitized {
            let data = self.stored(state)?;
            return Ok(ArchivedData { folder, subject: data.subject(state), data });
        }
        let owner = match self {
            Self::Resource(owner) => owner,
            Self::Database(database) => {
                let owner = state.services.stored(&database.instance)?.ownership()?.shares.get(&database.name).cloned();
                owner.ok_or_else(|| DeploymentError::refused(&database, "is the database of no resource on record. Name the resource, such as app:shop/database:db"))?
            }
        };
        Ok(ArchivedData { folder, subject: sanitized::subject(&owner), data: Self::Resource(owner) })
    }

    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::Resource(owner) => sanitized::subject(data::archive_owner(state, owner)),
        }
    }
}

impl From<&Data> for Selector {
    fn from(data: &Data) -> Self {
        match data {
            Data::Database(database) => Self::Database(database.clone()),
            Data::KeyValue(instance) | Data::Keys { instance, .. } => Self::Database(Database::key_value(instance.clone())),
            Data::Bucket { owner, .. } | Data::Volume(owner) => Self::Resource(owner.clone()),
            Data::Server(instance) => Self::Resource(Segment::Instance(instance.0.clone()).into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchivedData {
    #[schemars(with = "String")]
    pub folder: ArchiveFolder,
    pub subject: Subject,
    pub data: Selector,
}

impl fmt::Display for ArchivedData {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let copy = if self.folder == ArchiveFolder::Sanitized { "the sanitized copy of " } else { "" };
        write!(out, "{copy}{}", self.data)
    }
}

fn named(Subject { service, name }: &Subject) -> impl fmt::Display {
    fmt::from_fn(move |out| match service.parse::<Name>() {
        Ok(instance) => write!(out, "{instance}/{name}"),
        Err(_) => out.write_str(service),
    })
}

// --- [COVERAGE]

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct Coverage {
    pub archived: BTreeSet<Selector>,
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[display("{resource} on {instance} ({reason})")]
pub struct Exclusion {
    pub resource: Address,
    pub instance: Name,
    pub reason: ExclusionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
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
    #[display("no published version yet")]
    Unpublished,
    #[display("its machine was lost. Restore it before you archive it")]
    Awaited,
}

impl Coverage {
    pub(crate) fn lacks_data(&self) -> bool { self.archived.is_empty() && !self.excluded.iter().any(|exclusion| matches!(exclusion.reason, ExclusionReason::Unpublished | ExclusionReason::Awaited)) }

    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot) -> Self {
        let (lost, here) = (lost_machine::Awaited::of(state), named.id.name());
        let outside = |resource: Address, instance: &Name, reason| (resource.clone(), Err(Exclusion { resource, instance: instance.clone(), reason }));
        let hosted = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))).filter_map(|(instance, share)| {
            let reason = match &share.kind {
                ShareKind::Database { .. } if instance.hosting.provider().is_some() => ExclusionReason::HostedPostgres,
                ShareKind::Bucket(_) if instance.hosting.engine().is_none() => ExclusionReason::ObjectStorage,
                _ => return None,
            };
            Some(outside(share.owner.clone(), instance.name(), reason))
        });
        let declared = declared(instances, volumes(named));
        let declared = declared.map(|declared| (declared.owner.clone(), declared.exclusion(state, &lost, here).map_or_else(|| Ok(Selector::from(&declared.data)), Err)));
        let retained = state.services.instances.iter().filter(|(_, held)| held.keeps_data());
        let mounted = retained.clone().flat_map(|(name, held)| iter::once(held.address(name)).chain(held.volumes().filter_map(|volume| state.volumes.find(volume)).map(VolumeEntry::owner)));
        let managed = instances.iter().filter_map(|instance| instance.volume.as_ref().map(Address::from)).chain(mounted).collect::<BTreeSet<_>>();
        let services = retained.flat_map(|(name, held)| held.data(name).into_iter().map(move |resource| outside(resource, name, ExclusionReason::RetainedService)));
        let volumes = state.volumes.iter().filter(|volume| !managed.contains(&volume.owner()));
        let volumes = volumes.map(|volume| outside(volume.owner(), volume.machine().unwrap_or(here), ExclusionReason::RetainedVolume));
        let verdicts = services.chain(volumes).chain(hosted).chain(declared).collect::<BTreeMap<_, _>>();
        let (archived, excluded) = verdicts.into_values().partition_result();
        Self { archived, excluded }
    }
}

// --- [REPORTS]

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct CreatedArchives {
    pub archives: Vec<Archive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<DeploymentError>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cleared: BTreeMap<Address, Vec<Cleared>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<RemovedCopy>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub branches: BTreeMap<Name, String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Backups {
    pub stores: Vec<StoredArchives>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StoredArchives {
    pub store: Withheld<Store>,
    pub prefix: String,
    pub is_former: bool,
    pub is_continuous: bool,
    #[serde(flatten)]
    pub listing: Listing,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<ServerArchive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<DeploymentError>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ArchiveError {
    #[error("no retained archive `{selection}` for {data}")]
    Missing { data: Box<Data>, selection: Selection },
    #[error("{0}. `backup remove` plans its removal")]
    Unread(Box<Unread>),
}

impl From<Unread> for ArchiveError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}

impl Classified for ArchiveError {
    fn class(&self) -> FailureClass {
        match self {
            Self::Missing { .. } => FailureClass::Refused,
            Self::Unread(_) => FailureClass::Unavailable,
        }
    }

    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> { Some(SuggestedCall::BackupList(environment?.clone().into())) }
}

impl Classified for RepositoryError {
    fn class(&self) -> FailureClass { classed(self, self.kind()) }

    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> {
        let is_listed = matches!(self, Self::Archive { problem: Problem::Missing | Problem::Damaged { .. }, .. } | Self::Description { .. });
        environment.filter(|_| is_listed).map(|environment| SuggestedCall::BackupList(environment.clone().into()))
    }

    fn raised(self) -> DeploymentError {
        match self {
            Self::Unread(unread) => ArchiveError::Unread(unread).into(),
            error => Arc::new(error).into(),
        }
    }
}

impl CreatedArchives {
    pub(crate) fn into_failures(self) -> Vec<DeploymentError> { self.failures }

    fn beside(self, other: Self) -> Self {
        Self {
            archives: iter::chain(self.archives, other.archives).collect(),
            failures: iter::chain(self.failures, other.failures).collect(),
            excluded: iter::chain(self.excluded, other.excluded).collect(),
            cleared: iter::chain(self.cleared, other.cleared).collect(),
            copies: iter::chain(self.copies, other.copies).collect(),
            branches: iter::chain(self.branches, other.branches).collect(),
        }
    }
}

impl fmt::Display for CreatedArchives {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", described(&self.archives))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{failure}"))?;
        self.cleared.iter().flat_map(|(owner, cleared)| cleared.iter().map(move |cleared| (owner, cleared))).try_for_each(|(owner, cleared)| writeln!(out, "{owner}: {cleared}"))?;
        self.copies.iter().try_for_each(|copy| writeln!(out, "{copy}"))?;
        self.branches.iter().try_for_each(|(instance, server)| writeln!(out, "New previews start from {server}, a branch with the sanitized archives of {instance}"))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))
    }
}

impl Backups {
    pub fn archives(&self) -> impl Iterator<Item = &Archive> { self.stores.iter().flat_map(|store| &store.listing.archives) }

    pub fn servers(&self) -> impl Iterator<Item = &ServerArchive> { self.stores.iter().flat_map(|store| &store.servers) }

    fn failures(self) -> impl Iterator<Item = DeploymentError> {
        self.stores.into_iter().flat_map(|store| store.failures.into_iter().chain(store.listing.unread.into_iter().map(|unread| ArchiveError::from(unread).into())))
    }
}

fn described(archives: &[Archive]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        archives.iter().try_for_each(|archive @ Archive { subject, id, captured, expiry, bytes, hold, .. }| {
            write!(out, "{}  {id}  {captured}  {}  ", named(subject), bytesize::ByteSize(*bytes))?;
            match expiry {
                Expiry::Scheduled => out.write_str("scheduled"),
                Expiry::Never => out.write_str("on request"),
                Expiry::At(end) => write!(out, "former contents until {end}"),
            }?;
            match hold {
                Some(Hold::Until(until)) => writeln!(out, "  held until {until}"),
                Some(Hold::Indefinite) => writeln!(out, "  held"),
                None => writeln!(out),
            }?;
            match archive.read_description() {
                Ok(Contents::Postgres(backup::Snapshot { excluded, .. })) => excluded.iter().try_for_each(|extension| writeln!(out, "    comes without {extension}")),
                Ok(Contents::KeyValue(_) | Contents::Keys | Contents::Bucket(_) | Contents::Volume(_)) | Err(_) => Ok(()),
            }
        })
    })
}

impl fmt::Display for Backups {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.stores.iter().try_for_each(|StoredArchives { store, prefix, is_former, is_continuous, listing: Listing { archives, unread }, servers, failures }| {
            if *is_former {
                writeln!(out, "In {store}, which the environment left:")?;
            }
            write!(out, "{}", described(archives))?;
            unread.iter().try_for_each(|unread| writeln!(out, "{}", ArchiveError::from(unread.clone())))?;
            servers.iter().try_for_each(|server| write!(out, "{server}"))?;
            failures.iter().try_for_each(|failure| writeln!(out, "{failure}"))?;
            if *is_former && *is_continuous {
                writeln!(out, "pgBackRest archives of whole servers can be there under `{prefix}{}/`. `backup prune` deletes them once they are past the `keep` they had", ArchiveFolder::Continuous)?;
            }
            Ok(())
        })
    }
}

// --- [IMAGES]

#[derive(Debug, Clone)]
pub(crate) struct ArchivedImage {
    pub image: Reference,
    pub subject: String,
    pub until: Timestamp,
}

// --- [ACCESS]

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ArchiveAccess<Logins = Option<BTreeMap<String, String>>> {
    backend: Name,
    environment: Name,
    store: Store,
    credential: Option<VariableName>,
    logins: Logins,
}

impl<Logins> ArchiveAccess<Logins> {
    fn path(&self, folder: ArchiveFolder) -> String { format!("{}/{}/{folder}", self.backend, self.environment) }
}

impl ArchiveAccess {
    fn open(self) -> ArchiveAccess<Accounts> {
        let ambient = self.logins.is_none();
        let names = self.logins.into_iter().flatten().map(|(name, value)| (name, value.into())).collect();
        ArchiveAccess { logins: Secrets::new(names, ambient).accounts(), ..self }
    }
}

impl ArchiveAccess<Accounts> {
    async fn recorded(self, key: &SecretString) -> Result<ArchiveStore, DeploymentError> {
        let ArchiveAccess { store, logins, .. } = self.supplied().await?;
        Ok(ArchiveStore { name: store.name().to_owned(), settings: sealed(key, &store)?, credentials: sealed(key, &logins)? })
    }

    async fn supplied(self) -> Result<ArchiveAccess, DeploymentError> {
        let logins = Secret::for_store(&self.store, self.credential.as_ref()).supplied(self.logins.credentials().await?);
        Ok(ArchiveAccess { logins, ..self })
    }

    async fn folder(&self, folder: ArchiveFolder) -> Result<Repository, DeploymentError> {
        let bucket = self.logins.signed_in(&self.store, self.credential.as_ref()).await?;
        Ok(Repository::new(zirbana_backup::Store::open(&bucket).await?, &format!("{}/", self.path(folder))))
    }
}

impl Operator<'_> {
    pub(crate) fn archive_prefix(&self) -> String { format!("{}/{}/", self.document.backend, self.name()) }

    fn archive_access(&self, store: &Store, deletion: Option<&VariableName>) -> ArchiveAccess<Accounts> {
        ArchiveAccess {
            backend: self.document.backend.clone(),
            environment: self.name().clone(),
            store: store.clone(),
            credential: deletion.or_else(|| store.credential_scope()).cloned(),
            logins: self.accounts.clone(),
        }
    }
}

struct Archives<'run> {
    operator: Operator<'run>,
    policy: zirbana::backups::Backups,
    repository: OnceCell<Repository>,
}

impl<'run> Archives<'run> {
    // --- [OPENING]

    fn new(operator: &Operator<'run>, policy: &zirbana::backups::Backups) -> Self { Self { operator: operator.clone(), policy: policy.clone(), repository: OnceCell::new() } }

    fn open(operator: &Operator<'run>) -> Result<Self, DeploymentError> {
        let policy = operator.environment.backup.as_ref().ok_or_else(|| Site::from(&operator.environment.id).refuse("declares no backup destination"))?;
        Ok(Self::new(operator, policy))
    }

    fn all(operator: &Operator<'run>, state: &Snapshot) -> impl Iterator<Item = Self> {
        let opened = |policy: &zirbana::backups::Backups| Self::new(operator, policy);
        operator.environment.backup.iter().map(opened).chain(state.former_policies(operator.environment).into_iter().map(opened))
    }

    fn every(operator: &Operator<'run>, state: &Snapshot) -> Result<Vec<Self>, DeploymentError> {
        let stores = Self::all(operator, state).collect::<Vec<_>>();
        (!stores.is_empty()).then_some(stores).ok_or_else(|| Site::from(&operator.environment.id).refuse("declares no backup destination and has left none").into())
    }

    fn resuming(operator: &Operator<'run>, state: &Snapshot, store: &Withheld<Store>) -> Self {
        Self::at(operator, state, store).unwrap_or_else(|_| Self::new(operator, &zirbana::backups::Backups { store: Store::clone(store), .. }))
    }

    fn at(operator: &Operator<'run>, state: &Snapshot, store: &Withheld<Store>) -> Result<Self, DeploymentError> {
        let unknown = || DeploymentError::refused(operator.name(), format_args!("its plan names {store}, which the definition no longer names and the environment has left nothing in. Plan it again"));
        Self::all(operator, state).find(|archives| Withheld::from(archives.policy.store.clone()) == *store).ok_or_else(unknown)
    }

    async fn holding(operator: &Operator<'run>, selection: Option<(&Selector, &Selection)>) -> Result<Self, DeploymentError> {
        let state = &operator.state().await?;
        let mut stores = Self::every(operator, state)?;
        let finding = operator.run.bounded(async || {
            for (index, archives) in stores.iter().enumerate().filter(|_| stores.len() > 1) {
                if archives.holds(state, selection).await? {
                    return Ok(index);
                }
            }
            Ok::<_, DeploymentError>(0)
        });
        let index = finding.await?;
        Ok(stores.swap_remove(index))
    }

    async fn holds(&self, state: &Snapshot, selection: Option<(&Selector, &Selection)>) -> Result<bool, DeploymentError> {
        if !lost_machine::Awaited::of(state).is_empty() {
            return Ok(self.require_awaited(state).is_ok());
        }
        match selection {
            Some((selector, selection)) => Ok(self.repository().await?.find(&selector.subject(state), selection).await?.is_some()),
            None => Ok(!self.repository().await?.subjects(Versions::Current).await?.is_empty()),
        }
    }

    fn require_awaited(&self, state: &Snapshot) -> Result<(), DeploymentError> { lost_machine::Awaited::of(state).require_store(&self.operator.environment.id, Some(&self.policy.store)) }

    // --- [FORMER_STORES]

    fn is_former(&self) -> bool { !is_declared(self.operator.environment, &self.policy) }

    async fn forget_empty(&self, command: impl fmt::Display) -> Result<Option<Withheld<Store>>, DeploymentError> {
        let run = self.operator.run;
        if !self.is_former() || !run.bounded(async || self.is_empty().await).await? {
            return Ok(None);
        }
        let forgetting = self.operator.claimed(Scope::write([environment_address()]).reading([Segment::Backup]), command, async |claimed| {
            let is_empty = run.bounded(async || self.is_empty().await).await?;
            if is_empty {
                claimed.claim.update(|state| state.former_stores.retain(|_, former| former.policy.store != self.policy.store)).await?;
            }
            Ok(is_empty)
        });
        Ok(forgetting.await?.then(|| self.policy.store.clone().into()))
    }

    async fn is_empty(&self) -> Result<bool, DeploymentError> {
        let is_empty = async |folder| Ok::<_, DeploymentError>(self.deletion(folder).await?.subjects(Versions::All).await?.is_empty());
        if !is_empty(ArchiveFolder::Backups).await? || !is_empty(ArchiveFolder::Sanitized).await? {
            return Ok(false);
        }
        let Some(schedule) = ArchiveFolder::Continuous.schedule(&self.policy) else { return Ok(true) };
        let servers = RetentionPolicy { store: self.deleting()?, folder: ArchiveFolder::Continuous, schedule, declared: None };
        Ok(archiving::ExpiringServers::open(self.operator.local_docker().await?, &servers).await?.is_empty())
    }

    // --- [REPOSITORIES]

    async fn repository(&self) -> Result<&Repository, DeploymentError> { self.repository.get_or_try_init(async || self.folder(ArchiveFolder::Backups).await).await }

    async fn finished(&self) {
        if let Some(repository) = self.repository.get() {
            repository.finished().await;
        }
    }

    async fn current(&self) -> Result<Listing, DeploymentError> { self.operator.run.bounded(async || Ok(self.repository().await?.list(None, Versions::Current).await?)).await }

    async fn folder(&self, folder: ArchiveFolder) -> Result<Repository, DeploymentError> { self.operator.archive_access(&self.policy.store, None).folder(folder).await }

    fn deleting(&self) -> Result<ArchiveAccess<Accounts>, DeploymentError> {
        let Self { operator, policy, .. } = self;
        let missing = || {
            if self.is_former() {
                DeploymentError::refused(&policy.store, "the environment left it without `deletion`. Declare it again as `backup` with `deletion`, apply, and leave it then")
            } else {
                Site::from(&operator.environment.id).keys(&["backup", "deletion"]).refuse("deletion needs a credential separate from the archive writer").into()
            }
        };
        let deletion = policy.deletion.as_ref().ok_or_else(missing)?;
        Ok(operator.archive_access(&policy.store, Some(&deletion.credential)))
    }

    async fn deletion(&self, folder: ArchiveFolder) -> Result<Repository, DeploymentError> {
        self.require_separate_deletion().await?;
        self.deleting()?.folder(folder).await
    }

    async fn require_separate_deletion(&self) -> Result<(), DeploymentError> {
        let (credentials, writer) = (self.operator.accounts.credentials().await?, Secret::from(&self.policy.store));
        let is_shared = self.policy.deletion.as_ref().is_some_and(|deletion| writer.shares_login(credentials, &deletion.credential));
        let site = || Site::from(&self.operator.environment.id).keys(&["backup", "deletion", "credential"]);
        (!is_shared).ok_or_else(|| site().refuse("the archive writer and deletion worker use the same login").into())
    }

    async fn require_lock(&self) -> Result<(), DeploymentError> {
        let is_supported = self.policy.lock.is_none() || self.repository().await?.has_object_lock().await?;
        let missing = "its bucket does not lock single objects. Enable Object Lock at S3, object retention at Google or version-level immutability at Azure";
        is_supported.ok_or_else(|| DeploymentError::refused(&self.policy.store, missing))
    }

    async fn find(&self, data: &Data, state: &Snapshot, selection: &Selection) -> Result<(Archive, Contents), DeploymentError> {
        let archive = self.repository().await?.find(&data.subject(state), selection).await?.ok_or_else(|| ArchiveError::Missing { data: Box::new(data.clone()), selection: selection.clone() })?;
        let contents = archive.read_description::<Contents>()?;
        contents.require(data)?;
        Ok((archive, contents))
    }

    async fn read(&self, data: &Data, archive: &Archive) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let contents = archive.read_description::<Contents>()?;
        contents.require(data)?;
        Ok((contents, self.repository().await?.download(archive, NamedTempFile::new()?).await?.file))
    }

    async fn with_archiver<T>(&self, folder: ArchiveFolder, expiry: Expiry, work: impl AsyncFnOnce(&Archiver) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { operator, policy, .. } = self;
        operator.archive_access(&policy.store, None).with_archiver(operator.run, folder, expiry, folder.lock(policy), work).await
    }
}

// --- [REVIEW]

impl Context<'_> {
    pub(crate) async fn reviewed<T>(&self, scope: Scope, command: impl fmt::Display, work: impl AsyncFnOnce(Review<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        OptionFuture::from(self.to_operator().map(async |operator| Box::pin(operator.finish_restores()).await)).await.transpose()?;
        let reviewing = self.overlapping(scope, command, async |review| {
            review.state().require_idle(self.name(), None)?;
            work(review).await
        });
        reviewing.await
    }
}

impl Operator<'_> {
    pub(crate) async fn reviewed<T>(&self, scope: Scope, command: impl fmt::Display, work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        Context::reviewed(self, scope, command, async |review| work(review.at(self)).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SOURCES]

fn volumes(named: &Environment) -> impl Iterator<Item = Address> { named.volumes.iter().map(|volume| Address::from(&volume.id)) }

fn databases<'instances, P: ServicePlacement + 'instances>(instances: impl IntoIterator<Item = &'instances Instance<P>>) -> impl Iterator<Item = Database> {
    let data = instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Data::of(instance, share)));
    data.filter_map(|data| data.database().cloned())
}

fn borrowed(work: &Work) -> Option<&str> { if let Origin::Existing(name) = &work.of::<work::databases::Share>()?.origin { Some(name) } else { None } }

fn readers<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let server = state.services.address(instance);
    state.live().filter(move |(_, request)| request.dependencies.contains(&server) && borrowed(&request.work) == Some(name)).map(|(address, _)| address)
}

// --- [BACKUP]

impl Operator<'_> {
    pub async fn back_up(&self, folder: ArchiveFolder, data: Option<Selector>) -> Result<CreatedArchives, DeploymentError> {
        let (archives, named, is_sanitized) = (Archives::open(self)?, self.environment, folder == ArchiveFolder::Sanitized);
        self.finish_restores().await?;
        if is_sanitized {
            self.settle_server_copies().await?;
        }
        let state = self.state().await?;
        let selected = data.map(|data| data.within(folder, &state)).transpose()?;
        let selector = selected.as_ref().map(|selected| &selected.data);
        let instances = state.intent(self)?.resources.instances;
        let Sources { found, unread, excluded } = self.sources(folder, &instances, volumes(named), &state, selector).await;
        (!(found.is_empty() && unread.is_empty())).ok_or_else(|| uncovered(&named.id, folder, selector, excluded.first()))?;
        let outside = if is_sanitized || selector.is_some() { BTreeSet::new() } else { Coverage::of(&instances, named, &state).excluded };
        let making = archives.with_archiver(folder, Expiry::Never, async |archiver| {
            if !is_sanitized {
                self.run.bounded(async || archives.require_lock().await).await?;
            }
            let making = stream::iter(found.chunk_by(ArchiveSource::is_made_with)).then(async |sources| self.make(archiver, sources, &state).await);
            Ok(making.fold(CreatedArchives { failures: unread, excluded: &excluded | &outside, ..CreatedArchives::default() }, async |made, next| made.beside(next)).await)
        });
        let made = making.await?;
        if is_sanitized {
            return Ok(made.beside(Box::pin(archives.renew_branches(&instances)).await));
        }
        self.follow_recoverability().await;
        Ok(made)
    }

    async fn make(&self, archiver: &Archiver, sources: &[ArchiveSource], state: &Snapshot) -> CreatedArchives {
        let making = async {
            match sources {
                [ArchiveSource { image: Some(_), .. }, ..] => self.sanitize_server_copy(state, sources, archiver).await,
                [first, ..] if first.reads_server() => self.make_live(archiver, sources, state).await,
                _ => archiver.each(self.run, sources, async |source| self.capture(archiver, source, state).await).await,
            }
        };
        making.await.unwrap_or_else(|failure| {
            let failure = failure.during(format!("archive {}", sources.iter().flat_map(|source| &source.owners).format(" and ")));
            CreatedArchives { failures: vec![failure], ..CreatedArchives::default() }
        })
    }

    async fn make_live(&self, archiver: &Archiver, sources: &[ArchiveSource], state: &Snapshot) -> Result<CreatedArchives, DeploymentError> {
        let (servers, owners) = (sources.iter().filter_map(|source| source.data.server(state)).collect::<BTreeSet<_>>(), sources.iter().flat_map(|source| &source.owners));
        let reading = Scope::default().reading(servers.iter().map(claimed));
        let is_whole = sources.iter().all(|source| source.omission.is_none());
        let (scope, form) = if is_whole { (reading.writing(owners), "") } else { (reading.reading(owners.map(claimed)), " --sanitized") };
        let claiming = self.claimed(scope, format!("backup create {}{form}", self.name()), async |claimed| {
            let current = claimed.state();
            current.require_idle(self.name(), None)?;
            let pending = lost_machine::Awaited::of(&current);
            let is_same = sources.iter().all(|source| source.data.outside(&current, &pending).is_none());
            is_same.ok_or_else(|| Site::from(&self.environment.id).key("backup").refuse("the affected data changed while waiting for its archive. Review the replacement and retry"))?;
            archiver
                .each(self.run, sources, async |source| {
                    recovery::require_settled(&current, &source.data)?;
                    let captured = self.capture(archiver, source, &current).await?;
                    claimed.claim.require_current().await?;
                    Ok(captured)
                })
                .await
        });
        claiming.await
    }
}

fn uncovered(environment: &Id<{ Kind::Environment }>, folder: ArchiveFolder, selector: Option<&Selector>, excluded: Option<&Exclusion>) -> DeploymentError {
    match (excluded, selector, folder) {
        (Some(Exclusion { resource, reason, .. }), ..) => DeploymentError::refused(resource, format_args!("is outside the coverage of its archives ({reason})")),
        (None, Some(selector), ArchiveFolder::Sanitized) => DeploymentError::refused(selector, "states no `copies`, so nothing may hold a copy of it"),
        (None, Some(Selector::Database(database)), _) => database.unmanaged(),
        (None, Some(Selector::Resource(resource)), _) => DeploymentError::refused(resource, "choose a declared volume or self-hosted bucket"),
        (None, None, ArchiveFolder::Sanitized) => Site::from(environment).refuse("runs no app with a database, key-value store or bucket that states `copies`").into(),
        (None, None, _) => Site::from(environment).key("backup").refuse("covers no data on a machine").into(),
    }
}

// --- [LISTS]

impl Operator<'_> {
    pub async fn backups(&self, folder: ArchiveFolder, data: Option<Selector>, versions: Versions) -> Result<Backups, DeploymentError> {
        let state = self.state().await?;
        let (stores, data) = (Archives::every(self, &state)?, data.map(|data| data.within(folder, &state)).transpose()?);
        let subject = data.as_ref().map(|selected| &selected.subject);
        let selects = |instance: &Name| match data.as_ref().map(|selected| &selected.data) {
            None => true,
            Some(Selector::Database(database)) => *database.instance == *instance,
            Some(Selector::Resource(_)) => false,
        };
        let listing = stream::iter(&stores).then(async |archives| {
            let (policy, is_former) = (&archives.policy, archives.is_former());
            let listing = self.run.bounded(async || Ok::<_, DeploymentError>(archives.folder(folder).await?.list(subject, versions).await?));
            let reading = (folder == ArchiveFolder::Backups && !is_former).then(|| Box::pin(self.examined(selects)));
            let (listed, read) = tokio::join!(listing, OptionFuture::from(reading));
            let (examined, listed) = (read.transpose()?.unwrap_or_default(), if is_former { DeploymentError::contained(listed)? } else { Ok(listed?) });
            let (servers, unread): (_, Vec<_>) = examined.into_iter().map(|server| server.report(Timestamp::now())).partition_result();
            let (listing, failure) = listed.map_or_else(|failure| (Listing::default(), Some(failure)), |listing| (listing, None));
            Ok::<_, DeploymentError>(StoredArchives {
                store: policy.store.clone().into(),
                prefix: self.archive_prefix(),
                is_former,
                is_continuous: policy.continuous.is_some(),
                listing,
                servers,
                failures: failure.into_iter().chain(unread).collect(),
            })
        });
        Ok(Backups { stores: listing.try_collect().await? })
    }

    pub(crate) async fn current_backups(&self) -> Result<Listing, DeploymentError> { Archives::open(self)?.current().await }

    pub(crate) async fn archived_images(&self) -> Result<Vec<ArchivedImage>, DeploymentError> {
        let listed = [ArchiveFolder::Backups, ArchiveFolder::Sanitized].map(|folder| Box::pin(self.backups(folder, None, Versions::Current)));
        let listed: Vec<_> = DeploymentError::settled(listed).await?;
        let archives = listed.iter().flat_map(Backups::archives).filter_map(|archive| {
            let image = archive.read_description::<Contents>().map(|contents| contents.image().and_then(Result::ok)).transpose()?;
            Some(image.map(|image| ArchivedImage { image: image.reference, subject: named(&archive.subject).to_string(), until: archive.captured }).map_err(DeploymentError::from))
        });
        let continuous = listed.iter().flat_map(Backups::servers).flat_map(|server| server.intervals.iter().map(move |interval| (server, interval))).flat_map(|(server, interval)| {
            let images = interval.images.iter().filter_map(|image| image.parse::<PinnedImage>().ok());
            images.map(move |image| Ok(ArchivedImage { image: image.reference, subject: server.instance.to_string(), until: interval.until }))
        });
        let newest = DeploymentError::collected::<_, Vec<_>>(archives.chain(continuous))?.into_iter().into_grouping_map_by(|named| (named.image.digest().map(str::to_owned), named.subject.clone()));
        let newest = newest.max_by_key(|_, named| named.until).into_values().sorted_by_cached_key(|named| (named.subject.clone(), named.until)).collect();
        DeploymentError::all(listed.into_iter().flat_map(Backups::failures))?;
        Ok(newest)
    }
}

// --- [REQUIREMENTS]

impl Operator<'_> {
    pub(crate) async fn require_archive_store(&self) -> Result<(), DeploymentError> {
        let Some(policy) = &self.environment.backup else { return Ok(()) };
        let archives = Archives::new(self, policy);
        let opening = async || {
            archives.require_separate_deletion().await?;
            if policy.lock.is_none() && ArchiveFolder::schedules(policy).next().is_none() {
                return Ok(());
            }
            let deletion = policy.deletion.as_ref().filter(|deletion| deletion.on.is_some()).map(async |_| archives.deletion(ArchiveFolder::Backups).await);
            let writer = async {
                archives.repository().await?;
                archives.require_lock().await
            };
            let (writer, deletion) = tokio::join!(Box::pin(writer), OptionFuture::from(deletion));
            both(writer, deletion.transpose()).map(drop)
        };
        self.run.bounded(opening).await
    }
}

fn lock_end(period: zirbana::quantities::Duration) -> Timestamp { Timestamp::now().checked_add(core::time::Duration::from(period)).unwrap_or(Timestamp::MAX) }

// --- [RESERVATIONS]

impl Claimed<'_> {
    async fn reserve<'archive>(&self, archives: impl IntoIterator<Item = &'archive Archive>, repository: &Repository, request: Uuid) -> Result<(), DeploymentError> {
        self.each_archive(archives, async |archive| Ok(repository.reserve(archive, request, Extent::Subject).await?)).await
    }

    async fn release<'archive>(&self, archives: impl IntoIterator<Item = &'archive Archive>, repository: &Repository, request: Uuid) -> Result<(), DeploymentError> {
        self.each_archive(archives, async |archive| Ok(repository.release(&archive.subject, request).await?)).await
    }

    async fn each_archive<'archive>(
        &self,
        archives: impl IntoIterator<Item = &'archive Archive>,
        change: impl AsyncFn(&'archive Archive) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let changes = stream::iter(archives).map(async |archive| {
            self.claim.admit().await?;
            change(archive).await
        });
        DeploymentError::collected(changes.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archiving::{RecoverableInterval, ServerArchive};
pub use pruning::{Pruned, PrunedSubject, RetainedCopy, StoredCopy};
