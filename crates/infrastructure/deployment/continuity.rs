use core::{fmt, iter, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools, chain};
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
use zirbana_backup::{Archive, ArchiveId, Expiry, Extent, Hold, Listing, Problem, Repository, RepositoryError, Selection, Subject, Unread, Versions};
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_postgres::backup;
use zirbana_postgres::docker::Cleared;
use zirbana_provisioning::record::Request;
use zirbana_state::Scope;

use self::data::{Contents, Declared, declared};
use self::server_copies::RemovedCopy;
use self::sources::{ArchiveSource, Archiver, Sources};
use crate::accounts::credentials::Secret;
use crate::accounts::{Accounts, Secrets};
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::errors::failure::Suggestion;
use crate::errors::{Recovery, both};
use crate::operator::{Claimed, Context, Operator, Review};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Selector};
use crate::state::work::duties::{ArchiveFolder, ArchiveStore, RetentionPolicy};
use crate::state::work::{self, Infrastructure, Work};
use crate::state::{Snapshot, claimed, environment_address, sealed};
use crate::{DeploymentError, FailureClass, SuggestedCall};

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
        }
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
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot) -> Self {
        let hosted = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))).filter_map(|(instance, share)| {
            let reason = match &share.kind {
                ShareKind::Database { .. } if instance.hosting.provider().is_some() => ExclusionReason::HostedPostgres,
                ShareKind::Bucket(_) if instance.hosting.engine().is_none() => ExclusionReason::ObjectStorage,
                _ => return None,
            };
            Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
        });
        let (covered, unavailable): (BTreeMap<_, _>, BTreeSet<_>) = declared(instances, volumes(named)).partition_map(|Declared { data, owner, .. }| {
            let reason = match &data {
                data if data.covered(state) => return Either::Left((owner, Selector::from(data))),
                Data::Volume(_) if state.volumes.named_at(&owner).is_some_and(|(_, volume)| volume.awaits_version()) => ExclusionReason::Unpublished,
                Data::Volume(_) if data::owns_archive(state, &owner) => ExclusionReason::RetainedService,
                _ => ExclusionReason::Occupied,
            };
            Either::Right(Exclusion { resource: owner, instance: data.machine(state).unwrap_or_else(|_| named.id.name()).clone(), reason })
        });
        let retained = state.services.instances.iter().filter(|(_, held)| held.keeps_data());
        let mounted = retained.clone().flat_map(|(name, held)| iter::once(held.address(name)).chain(held.volumes().filter_map(|volume| state.volumes.find(volume)).map(VolumeEntry::owner)));
        let managed = instances.iter().filter_map(|instance| instance.volume.as_ref().map(Address::from)).chain(mounted).chain(unavailable.iter().map(|entry| entry.resource.clone()));
        let managed = managed.collect::<BTreeSet<_>>();
        let services = retained.flat_map(|(name, held)| held.data(name).into_iter().map(|resource| (resource, name.0.clone(), ExclusionReason::RetainedService)));
        let volumes = state.volumes.iter().filter(|volume| !managed.contains(&volume.owner()));
        let volumes = volumes.map(|volume| (volume.owner(), volume.machine().unwrap_or_else(|| named.id.name()).clone(), ExclusionReason::RetainedVolume));
        let left = services.chain(volumes).filter(|(resource, ..)| !covered.contains_key(resource)).map(|(resource, instance, reason)| Exclusion { resource, instance, reason });
        let excluded = hosted.chain(left).chain(unavailable.iter().cloned()).collect();
        Self { archived: covered.into_values().collect(), excluded }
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

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct Backups {
    #[serde(flatten)]
    pub listing: Listing,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continuous: Vec<ServerArchive>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<DeploymentError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former: Vec<FormerArchives>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormerArchives {
    pub store: Withheld<Store>,
    pub prefix: String,
    #[serde(flatten)]
    pub listing: Listing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<DeploymentError>,
    pub is_continuous: bool,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ArchiveError {
    #[error("no retained archive for {0}")]
    Missing(Box<Data>),
    #[error("{0}. `backup remove` plans its removal")]
    Unread(Box<Unread>),
}

impl From<Unread> for ArchiveError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}

impl From<ArchiveError> for DeploymentError {
    fn from(error: ArchiveError) -> Self {
        let class = match error {
            ArchiveError::Missing(_) => FailureClass::Refused,
            ArchiveError::Unread(_) => FailureClass::Unavailable,
        };
        Self::raised(Recovery { class, next: Some(Suggestion::Here(SuggestedCall::BackupList)), .. }, error)
    }
}

impl From<RepositoryError> for DeploymentError {
    fn from(error: RepositoryError) -> Self {
        let next = match error {
            RepositoryError::Unread(unread) => return ArchiveError::Unread(unread).into(),
            RepositoryError::Archive { problem: Problem::Missing | Problem::Damaged { .. }, .. } | RepositoryError::Description { .. } => Some(Suggestion::Here(SuggestedCall::BackupList)),
            _ => None,
        };
        Self::raised(Recovery { class: FailureClass::from(&error), next, .. }, error)
    }
}

impl CreatedArchives {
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

    fn lacking(self, unread: Vec<(Address, DeploymentError)>) -> Self {
        let unread = unread.into_iter().map(|(owner, error)| error.during(format!("archive {owner}")));
        Self { failures: self.failures.into_iter().chain(unread).collect(), ..self }
    }
}

impl fmt::Display for CreatedArchives {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", described(&self.archives))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}", Report::new(failure)))?;
        self.cleared.iter().flat_map(|(owner, cleared)| cleared.iter().map(move |cleared| (owner, cleared))).try_for_each(|(owner, cleared)| writeln!(out, "{owner}: {cleared}"))?;
        self.copies.iter().try_for_each(|copy| writeln!(out, "{copy}"))?;
        self.branches.iter().try_for_each(|(instance, server)| writeln!(out, "New previews start from {server}, a branch with the sanitized archives of {instance}"))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))
    }
}

impl Backups {
    fn listings(&self) -> impl Iterator<Item = &Listing> { iter::once(&self.listing).chain(self.former.iter().map(|former| &former.listing)) }

    fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let (listings, unlisted): (Vec<_>, Vec<_>) = self.former.into_iter().map(|former| (former.listing, former.failure)).unzip();
        let unread = iter::once(self.listing).chain(listings).flat_map(|listing| listing.unread).map(|unread| ArchiveError::from(unread).into());
        chain!(self.failures, unlisted.into_iter().flatten(), unread)
    }
}

fn described(archives: &[Archive]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        archives.iter().try_for_each(|archive @ Archive { subject, captured, expiry, bytes, hold, .. }| {
            write!(out, "{}  {}  {captured}  {}  ", named(subject), ArchiveId::from(archive), bytesize::ByteSize(*bytes))?;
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
        let listed = |out: &mut fmt::Formatter<'_>, Listing { archives, unread }: &Listing| {
            write!(out, "{}", described(archives))?;
            unread.iter().try_for_each(|unread| writeln!(out, "{}", ArchiveError::from(unread.clone())))
        };
        listed(out, &self.listing)?;
        self.continuous.iter().try_for_each(|ServerArchive { instance, intervals, problems }| {
            intervals.iter().try_for_each(|RecoverableInterval { timeline, from, until, is_current, base_backups, .. }| {
                let end = if *is_current { ", and it goes on" } else { "" };
                writeln!(out, "{instance}  any moment from {from} until {until}{end}  timeline {timeline}  {} base backups", base_backups.len())
            })?;
            problems.iter().try_for_each(|problem| writeln!(out, "{instance}: {problem}"))
        })?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}", Report::new(failure)))?;
        self.former.iter().try_for_each(|FormerArchives { store, prefix, listing, failure, is_continuous }| {
            writeln!(out, "In {store}, which the environment left:")?;
            listed(out, listing)?;
            failure.iter().try_for_each(|failure| writeln!(out, "{}", Report::new(failure)))?;
            if *is_continuous {
                writeln!(out, "pgBackRest archives of whole servers can be there under `{prefix}{}/`. `backup prune` deletes them once they are past the `keep` they had", ArchiveFolder::Continuous)
            } else {
                Ok(())
            }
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

    async fn archive_folder(&self, folder: ArchiveFolder, store: &Store) -> Result<Repository, DeploymentError> { self.archive_access(store, None).folder(folder).await }
}

struct Archives<'run> {
    operator: Operator<'run>,
    policy: zirbana::backups::Backups,
    is_former: bool,
    repository: OnceCell<Repository>,
}

impl<'run> Archives<'run> {
    // --- [OPENING]

    fn new(operator: &Operator<'run>, policy: &zirbana::backups::Backups, is_former: bool) -> Self {
        Self { operator: operator.clone(), policy: policy.clone(), is_former, repository: OnceCell::new() }
    }

    fn open(operator: &Operator<'run>) -> Result<Self, DeploymentError> {
        let policy = operator.environment.backup.as_ref().ok_or_else(|| Site::from(&operator.environment.id).refuse("declares no backup destination"))?;
        Ok(Self::new(operator, policy, false))
    }

    fn all(operator: &Operator<'run>, state: &Snapshot) -> impl Iterator<Item = Self> {
        let former = state.former_policies(operator.environment).into_iter().map(|policy| Self::new(operator, policy, true));
        operator.environment.backup.iter().map(|policy| Self::new(operator, policy, false)).chain(former)
    }

    fn every(operator: &Operator<'run>, state: &Snapshot) -> Result<Vec<Self>, DeploymentError> {
        let stores = Self::all(operator, state).collect::<Vec<_>>();
        (!stores.is_empty()).then_some(stores).ok_or_else(|| Site::from(&operator.environment.id).refuse("declares no backup destination and has left none").into())
    }

    fn resuming(operator: &Operator<'run>, state: &Snapshot, store: &Withheld<Store>) -> Self {
        Self::at(operator, state, store).unwrap_or_else(|_| Self::new(operator, &zirbana::backups::Backups { store: Store::clone(store), .. }, true))
    }

    fn at(operator: &Operator<'run>, state: &Snapshot, store: &Withheld<Store>) -> Result<Self, DeploymentError> {
        let unknown = || refused(operator.name(), format_args!("its plan names {store}, which the definition no longer names and the environment has left nothing in. Plan it again"));
        Self::all(operator, state).find(|archives| Withheld::from(archives.policy.store.clone()) == *store).ok_or_else(unknown)
    }

    async fn holding(operator: &Operator<'run>, selection: Option<(&Selector, &Selection)>) -> Result<Self, DeploymentError> {
        let state = &operator.state().await?;
        let stores = Self::every(operator, state)?;
        let finding = operator.run.bounded(async || {
            let [_, _, ..] = stores.as_slice() else { return Ok(0) };
            let holding = stream::iter(stores.iter().enumerate()).then(async |(index, archives)| Ok::<_, DeploymentError>(archives.holds(state, selection).await?.then_some(index)));
            Ok::<_, DeploymentError>(pin!(holding.try_filter_map(async |index| Ok(index))).try_next().await?.unwrap_or_default())
        });
        let index = finding.await?;
        stores.into_iter().nth(index).ok_or_else(|| refused(operator.name(), "has no archive store"))
    }

    async fn holds(&self, state: &Snapshot, selection: Option<(&Selector, &Selection)>) -> Result<bool, DeploymentError> {
        if !lost_machine::Awaited::of(state).is_empty() {
            return Ok(self.require_awaited(state).is_ok());
        }
        match selection {
            Some((selector, selection)) => Ok(self.repository().await?.select(&selector.subject(state), selection).await?.is_some()),
            None => Ok(!self.repository().await?.subjects(Versions::Current).await?.is_empty()),
        }
    }

    fn require_awaited(&self, state: &Snapshot) -> Result<(), DeploymentError> { lost_machine::Awaited::of(state).require_store(&self.operator.environment.id, Some(&self.policy.store)) }

    // --- [FORMER_STORES]

    async fn forget_empty(&self, command: impl fmt::Display) -> Result<Option<Withheld<Store>>, DeploymentError> {
        let run = self.operator.run;
        if !self.is_former || !run.bounded(async || self.is_empty().await).await? {
            return Ok(None);
        }
        let forgetting = self.operator.claimed(Scope::write([environment_address()]).reading([Segment::Backup]), command, async |claimed| {
            let is_empty = run.bounded(async || self.is_empty().await).await?;
            if is_empty {
                let forgetting = claimed.claim.update(|state| {
                    state.former_stores.retain(|_, former| former.policy.store != self.policy.store);
                    Ok::<_, DeploymentError>(())
                });
                forgetting.await?;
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
        let (docker, servers) = (self.operator.local_docker().await?, RetentionPolicy { store: self.deleting()?, folder: ArchiveFolder::Continuous, schedule, declared: None });
        Ok(archiving::Expiry::open(self.operator.run, docker, &servers).await?.is_empty())
    }

    // --- [REPOSITORIES]

    async fn repository(&self) -> Result<&Repository, DeploymentError> {
        self.repository.get_or_try_init(async || self.operator.archive_folder(ArchiveFolder::Backups, &self.policy.store).await).await
    }

    async fn finished(&self) {
        if let Some(repository) = self.repository.get() {
            repository.finished().await;
        }
    }

    async fn sanitized(&self) -> Result<Repository, DeploymentError> { self.operator.archive_folder(ArchiveFolder::Sanitized, &self.policy.store).await }

    fn deleting(&self) -> Result<ArchiveAccess<Accounts>, DeploymentError> {
        let Self { operator, policy, is_former, .. } = self;
        let missing = || {
            if *is_former {
                refused(&policy.store, "the environment left it without `deletion`. Declare it again as `backup` with `deletion`, apply, and leave it then")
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

    async fn read(&self, data: &Data, archive: &Archive) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let contents = archive.read_description::<Contents>()?;
        contents.require(data)?;
        Ok((contents, self.repository().await?.download(archive, NamedTempFile::new()?).await?))
    }

    async fn archiver(&self, folder: ArchiveFolder, expiry: Expiry) -> Result<Archiver, DeploymentError> {
        let (originals, repository) = (self.repository().await?.clone(), self.operator.archive_folder(folder, &self.policy.store).await?);
        let lock = self.policy.lock.filter(|_| folder == ArchiveFolder::Backups);
        Ok(Archiver { id: Uuid::now_v7(), originals, repository, expiry, lock })
    }
}

// --- [REVIEW]

impl Context<'_> {
    pub(crate) async fn reviewed<T>(&self, scope: Scope, command: impl fmt::Display, work: impl AsyncFnOnce(Review<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        OptionFuture::from(self.to_operator().map(async |operator| Box::pin(operator.finish_restores()).await)).await.transpose()?;
        let reviewing = self.overlapping(scope, command, async |review| {
            review.state().require_idle(&self.name(), None)?;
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

pub(super) fn refused(subject: impl fmt::Display, reason: impl fmt::Display) -> DeploymentError { DeploymentError::Destination { name: subject.to_string(), reason: reason.to_string() } }

// --- [SOURCES]

fn volumes(named: &Environment) -> impl Iterator<Item = Address> { named.volumes.iter().map(|volume| Address::from(&volume.id)) }

fn databases<'instances, P: ServicePlacement + 'instances>(instances: impl IntoIterator<Item = &'instances Instance<P>>) -> impl Iterator<Item = Database> {
    let data = instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Data::of(instance, share)));
    data.filter_map(|data| data.database().cloned())
}

fn borrowed(work: &Work) -> Option<&str> { if let Origin::Existing(name) = &work.of::<work::databases::Share>()?.origin { Some(name) } else { None } }

fn readers<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let server = state.services.address(instance);
    let reads = move |request: &Request<Infrastructure>| request.dependencies.contains(&server) && borrowed(&request.work) == Some(name);
    state.records.iter().filter(move |(_, record)| record.live().any(&reads)).map(|(address, _)| address)
}

// --- [BACKUP]

impl Operator<'_> {
    pub async fn back_up(&self, folder: ArchiveFolder, selector: Option<&Selector>) -> Result<CreatedArchives, DeploymentError> {
        let (archives, run, named, is_sanitized) = (Archives::open(self)?, self.run, self.environment, folder == ArchiveFolder::Sanitized);
        self.finish_restores().await?;
        OptionFuture::from(is_sanitized.then(|| self.settle_server_copies())).await.transpose()?;
        let state = self.state().await?;
        let instances = placement(self.document, named, &state.native())?.resources.instances;
        let Sources { found, unread, excluded } = self.sources(folder, &instances, volumes(named), &state, selector).await;
        (!(found.is_empty() && unread.is_empty())).ok_or_else(|| uncovered(&named.id, folder, selector, excluded.first()))?;
        let outside = if is_sanitized || selector.is_some() { BTreeSet::new() } else { Coverage::of(&instances, named, &state).excluded };
        let opening = async || {
            let archiver = archives.archiver(folder, Expiry::Never).await?;
            OptionFuture::from((!is_sanitized).then(|| check_lock(&archiver.repository, &archives.policy))).await.transpose()?;
            Ok::<_, DeploymentError>(archiver)
        };
        let archiver = run.bounded(opening).await?;
        let (hosted, placed): (Vec<_>, Vec<_>) = found.into_iter().partition(|source| source.image.is_some());
        let working = async {
            let made = Box::pin(self.make(&archiver, placed, &state)).await?;
            let copying = stream::iter(hosted.chunk_by(|one, next| one.data.instance() == next.data.instance())).then(async |databases| self.sanitize_server_copy(&state, databases, &archiver).await);
            Ok::<_, DeploymentError>(Box::pin(copying.fold(made, async |made, copied| made.beside(copied))).await)
        };
        let made = run.settling(working, archiver.repository.finished()).await?;
        let made = CreatedArchives { excluded: &excluded | &outside, ..made.lacking(unread) };
        if is_sanitized {
            return Ok(Box::pin(archives.renew_branches(&instances, made)).await);
        }
        self.follow_recoverability().await;
        Ok(made)
    }

    async fn make(&self, archiver: &Archiver, sources: Vec<ArchiveSource>, state: &Snapshot) -> Result<CreatedArchives, DeploymentError> {
        let (live, stored): (Vec<_>, Vec<_>) = sources.into_iter().partition(ArchiveSource::reads_server);
        let (whole, copied): (Vec<_>, Vec<_>) = live.into_iter().partition(|source| source.omission.is_none());
        let made = OptionFuture::from((!whole.is_empty()).then(|| self.make_live(archiver, &whole, state))).await.transpose()?.unwrap_or_default();
        let copying = stream::iter(copied.chunks(1)).then(async |bucket| {
            let refused = |failure: DeploymentError| failure.during(format!("archive {}", bucket.iter().flat_map(|source| &source.owners).format(" and ")));
            self.make_live(archiver, bucket, state).await.unwrap_or_else(|failure| CreatedArchives { failures: vec![refused(failure)], ..CreatedArchives::default() })
        });
        let made = copying.fold(made, async |made, copied| made.beside(copied)).await;
        Ok(made.beside(archiver.each(self.run, &stored, async |source| self.archive(archiver, source, state, None).await).await?))
    }

    async fn make_live(&self, archiver: &Archiver, sources: &[ArchiveSource], state: &Snapshot) -> Result<CreatedArchives, DeploymentError> {
        let (whole, copied): (Vec<_>, Vec<_>) = sources.iter().partition(|source| source.omission.is_none());
        let read = sources.iter().filter_map(|source| source.data.server(state)).chain(copied.iter().flat_map(|source| &source.owners).cloned()).collect::<BTreeSet<_>>();
        let scope = Scope::write(whole.iter().flat_map(|source| &source.owners)).reading(read.iter().map(claimed));
        let command = format!("backup create {}{}", self.name(), if whole.is_empty() { " --sanitized" } else { "" });
        let claiming = self.claimed(scope, command, async |claimed| {
            let current = claimed.state();
            current.require_idle(self.name(), None)?;
            let pending = lost_machine::Awaited::of(&current);
            sources
                .iter()
                .all(|ArchiveSource { data, .. }| data.covered(&current) && !pending.includes(data))
                .ok_or_else(|| Site::from(&self.environment.id).key("backup").refuse("the affected data changed while waiting for its archive. Review the replacement and retry"))?;
            archiver.each(self.run, sources, async |source| self.archive(archiver, source, &current, Some(claimed.claim)).await).await
        });
        claiming.await
    }
}

fn uncovered(environment: &Id<{ Kind::Environment }>, folder: ArchiveFolder, selector: Option<&Selector>, excluded: Option<&Exclusion>) -> DeploymentError {
    match (excluded, selector, folder) {
        (Some(Exclusion { resource, reason, .. }), ..) => refused(resource, format_args!("is outside the coverage of its archives ({reason})")),
        (None, Some(selector), ArchiveFolder::Sanitized) => refused(selector, "states no `copies`, so nothing may hold a copy of it"),
        (None, Some(Selector::Database(database)), _) => database.unmanaged(),
        (None, Some(Selector::Resource(resource)), _) => refused(resource, "choose a declared volume or self-hosted bucket"),
        (None, None, ArchiveFolder::Sanitized) => Site::from(environment).refuse("runs no app with a database, key-value store or bucket that states `copies`").into(),
        (None, None, _) => Site::from(environment).key("backup").refuse("covers no data on a machine").into(),
    }
}

// --- [LISTS]

impl Operator<'_> {
    pub async fn backups(&self, selector: Option<&Selector>, versions: Versions) -> Result<Backups, DeploymentError> {
        let stores = Archives::every(self, &self.state().await?)?;
        let selects = |instance: &Name| match selector {
            None => true,
            Some(Selector::Database(database)) => *database.instance == *instance,
            Some(Selector::Resource(_)) => false,
        };
        let (copies, servers) = tokio::join!(listed_in(&stores, async |archives| listed(archives, selector, versions).await), Box::pin(self.continuous_archives(selects)));
        let (copies, (continuous, failures)) = both(copies, servers)?;
        Ok(Backups { continuous, failures, ..copies })
    }

    pub(crate) async fn current_backups(&self) -> Result<Listing, DeploymentError> {
        let archives = Archives::open(self)?;
        self.run.bounded(async || listed(&archives, None, Versions::Current).await).await
    }

    pub(crate) async fn archived_images(&self) -> Result<Vec<ArchivedImage>, DeploymentError> {
        let (own, sanitized) = tokio::join!(Box::pin(self.backups(None, Versions::Current)), Box::pin(self.sanitized_archives(None, Versions::Current)));
        let (own, sanitized) = both(own, sanitized)?;
        let archives = own.listings().chain(sanitized.listings()).flat_map(|listing| &listing.archives).filter_map(|archive| {
            let image = archive.read_description::<Contents>().map(|contents| contents.image().and_then(Result::ok)).transpose()?;
            Some(image.map(|image| ArchivedImage { image, subject: named(&archive.subject).to_string(), until: archive.captured }).map_err(DeploymentError::from))
        });
        let continuous = own.continuous.iter().flat_map(|server| server.intervals.iter().map(move |interval| (server, interval))).flat_map(|(server, interval)| {
            let images = interval.images.iter().filter_map(|image| image.parse::<Reference>().ok().filter(|image| image.digest().is_some()));
            images.map(move |image| Ok(ArchivedImage { image, subject: server.instance.to_string(), until: interval.until }))
        });
        let newest = DeploymentError::collected(archives.chain(continuous))?.into_iter().into_grouping_map_by(|named| (named.image.digest().map(str::to_owned), named.subject.clone()));
        let newest = newest.max_by_key(|_, named| named.until).into_values().sorted_by_cached_key(|named| (named.subject.clone(), named.until)).collect();
        DeploymentError::all(own.failures().chain(sanitized.failures()))?;
        Ok(newest)
    }
}

async fn listed(archives: &Archives<'_>, selector: Option<&Selector>, versions: Versions) -> Result<Listing, DeploymentError> {
    let subject = match selector {
        None => None,
        Some(Selector::Database(database)) => Some(database.subject()),
        Some(selector @ Selector::Resource(owner)) => {
            let state = archives.operator.state().await?;
            data::owns_archive(&state, owner).ok_or_else(|| refused(owner, "another resource owns its archive history"))?;
            Some(selector.subject(&state))
        }
    };
    Ok(archives.repository().await?.list(subject.as_ref(), versions).await?)
}

async fn listed_in<'run>(stores: &[Archives<'run>], listing: impl AsyncFn(&Archives<'run>) -> Result<Listing, DeploymentError>) -> Result<Backups, DeploymentError> {
    let mut backups = Backups::default();
    for archives in stores {
        let Archives { operator, policy, is_former, .. } = archives;
        let listed = operator.run.bounded(async || listing(archives).await).await;
        if *is_former {
            let (listing, failure) = DeploymentError::contained(listed)?.map_or_else(|failure| (Listing::default(), Some(failure)), |listing| (listing, None));
            backups.former.push(FormerArchives { store: policy.store.clone().into(), prefix: operator.archive_prefix(), listing, failure, is_continuous: policy.continuous.is_some() });
        } else {
            backups.listing = listed?;
        }
    }
    Ok(backups)
}

// --- [REQUIREMENTS]

impl Operator<'_> {
    pub(crate) async fn require_archive_store(&self) -> Result<(), DeploymentError> {
        let Some(policy) = &self.environment.backup else { return Ok(()) };
        let opening = async || {
            Archives::open(self)?.require_separate_deletion().await?;
            if policy.lock.is_none() && ArchiveFolder::schedules(policy).next().is_none() {
                return Ok(());
            }
            let writer = async { check_lock(&self.archive_folder(ArchiveFolder::Backups, &policy.store).await?, policy).await };
            let deletion = policy.deletion.as_ref().filter(|deletion| deletion.on.is_some());
            let deletion = deletion.map(async |deletion| self.archive_access(&policy.store, Some(&deletion.credential)).folder(ArchiveFolder::Backups).await);
            let (writer, deletion) = tokio::join!(Box::pin(writer), OptionFuture::from(deletion));
            both(writer, deletion.transpose()).map(drop)
        };
        self.run.bounded(opening).await
    }
}

async fn check_lock(repository: &Repository, policy: &zirbana::backups::Backups) -> Result<(), DeploymentError> {
    let is_supported = match policy.lock {
        Some(_) => repository.has_object_lock().await?,
        None => true,
    };
    is_supported.ok_or_else(|| refused(&policy.store, "its bucket does not lock single objects. Enable Object Lock at S3, object retention at Google or version-level immutability at Azure"))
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
        DeploymentError::all(changes.buffer_unordered(self.run.parallel.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archiving::{PrunedServer, RecoverableInterval, ServerArchive};
pub use pruning::{Pruned, PrunedSubject};
