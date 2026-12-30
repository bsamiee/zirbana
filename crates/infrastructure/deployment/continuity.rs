use core::num::NonZero;
use core::{fmt, iter, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_backup::{Archive, ArchiveId, Capture, Expiry, Extent, Hold, Listing, Problem, Repository, RepositoryError, Selection, Subject, Unread, Versions};
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_postgres::backup::Snapshot as DatabaseSnapshot;
use zirbana_postgres::docker::Cleared;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use self::data::{Contents, Declared, declared, sources};
use self::server_copies::RemovedCopy;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::errors::failure::Suggestion;
use crate::errors::{Recovery, both};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::volumes::{NamedVolume, VolumeEntry};
use crate::state::work::continuity::{Data, Database, StoredArchive, Submission};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::{self, Infrastructure, Resource, Work};
use crate::state::{Claim, Review, Snapshot, claimed, environment_address};
use crate::{DeploymentError, FailureClass, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod archiving;
pub(crate) mod branches;
pub mod copies;
pub mod data;
pub mod failover;
pub mod loading;
pub(crate) mod lost_machine;
pub(crate) mod previews;
pub(crate) mod pruning;
pub(crate) mod recoverability;
pub mod recovery;
pub mod rehearsal;
pub mod removal;
pub(crate) mod replacement;
pub mod restoration;
pub(crate) mod sanitized;
pub(crate) mod schedule;
pub mod server_copies;
pub(crate) mod shared;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Selector {
    Database(Database),
    Resource(Address),
}

impl Selector {
    pub(crate) fn selects(&self, data: &Data) -> bool { *self == Self::from(data) }

    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::Resource(owner) => data::archived_subject(state, owner),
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

// --- [COVERAGE]

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Coverage {
    pub databases: BTreeSet<Database>,
    pub resources: BTreeSet<Address>,
    pub excluded: BTreeSet<Exclusion>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, JsonSchema)]
#[display("{resource} on {instance} ({reason})")]
pub struct Exclusion {
    pub resource: Address,
    pub instance: Name,
    pub reason: ExclusionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, JsonSchema)]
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
}

impl Coverage {
    pub(crate) fn of(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: Option<&Snapshot>) -> Self {
        let hosted = instances.iter().flat_map(|instance| {
            instance.shares.iter().filter_map(move |share| {
                let reason = match &share.kind {
                    ShareKind::Database { .. } if instance.hosting.provider().is_some() => ExclusionReason::HostedPostgres,
                    ShareKind::Bucket(_) if instance.hosting.engine().is_none() => ExclusionReason::ObjectStorage,
                    _ => return None,
                };
                Some(Exclusion { resource: share.owner.clone(), instance: instance.name().clone(), reason })
            })
        });
        let (covered, unavailable): (Vec<_>, Vec<_>) = declared(instances, volumes(named)).partition_map(|Declared { data, owner, .. }| match state.filter(|state| !data.covered(state)) {
            None => Either::Left((data, owner)),
            Some(state) => {
                let instance = data.machine(state).unwrap_or_else(|_| named.id.name()).clone();
                let recorded = state.volumes.named_at(&owner).map(|(_, volume)| volume);
                let reason = match data {
                    Data::Volume(_) if recorded.is_some_and(NamedVolume::awaits_version) => ExclusionReason::Unpublished,
                    Data::Volume(_) if data::owns_archive(state, &owner) => ExclusionReason::RetainedService,
                    _ => ExclusionReason::Occupied,
                };
                Either::Right(Exclusion { resource: owner, instance, reason })
            }
        });
        let owners = covered.iter().map(|(_, owner)| owner.clone()).collect::<BTreeSet<_>>();
        let (databases, resources) = covered.iter().partition_map(|(data, _)| match Selector::from(data) {
            Selector::Database(database) => Either::Left(database),
            Selector::Resource(owner) => Either::Right(owner),
        });
        let Some(state) = state else { return Self { databases, resources, excluded: hosted.collect() } };
        let is_uncovered = |owner: &Address| !owners.contains(owner);
        let retained = state.services.instances.iter().filter(|(_, held)| held.keeps_data());
        let mounted = retained.clone().flat_map(|(name, held)| {
            let volumes = held.volumes().filter_map(|volume| state.volumes.find(volume)).map(VolumeEntry::owner);
            iter::once(held.address(name)).chain(volumes)
        });
        let managed = instances.iter().filter_map(|instance| instance.volume.as_ref().map(Address::from)).chain(mounted).chain(unavailable.iter().map(|entry| entry.resource.clone()));
        let managed = managed.collect::<BTreeSet<_>>();
        let services = retained
            .flat_map(|(name, held)| held.data(name).into_iter().filter(is_uncovered).map(move |resource| Exclusion { resource, instance: name.0.clone(), reason: ExclusionReason::RetainedService }));
        let volumes = state.volumes.iter().map(|volume| (volume.owner(), volume.machine().unwrap_or_else(|| named.id.name())));
        let volumes = volumes.filter(|(owner, _)| is_uncovered(owner) && !managed.contains(owner));
        let volumes = volumes.map(|(resource, instance)| Exclusion { resource, instance: instance.clone(), reason: ExclusionReason::RetainedVolume });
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
    pub continuous: Vec<ServerArchive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<Exclusion>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cleared: BTreeMap<Address, Vec<Cleared>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<RemovedCopy>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub branches: BTreeMap<Name, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub former: Vec<FormerArchives>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormerArchives {
    pub store: Withheld<Store>,
    pub prefix: String,
    pub archives: Vec<Archive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub is_continuous: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Failure {
    pub subject: Subject,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ArchiveError {
    #[error("no retained archive for {0}")]
    Missing(Box<Data>),
    #[error("{0}. `backup remove` plans its removal")]
    Unread(Box<Unread>),
    #[error("the report lists backups that failed")]
    Incomplete,
}

impl From<Unread> for ArchiveError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}

impl From<ArchiveError> for DeploymentError {
    fn from(error: ArchiveError) -> Self {
        let class = match error {
            ArchiveError::Missing(_) => FailureClass::Refused,
            ArchiveError::Unread(_) | ArchiveError::Incomplete => FailureClass::Unavailable,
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

impl Backups {
    fn beside(self, other: Self) -> Self {
        Self {
            archives: iter::chain(self.archives, other.archives).collect(),
            continuous: iter::chain(self.continuous, other.continuous).collect(),
            unread: iter::chain(self.unread, other.unread).collect(),
            failures: iter::chain(self.failures, other.failures).collect(),
            excluded: iter::chain(self.excluded, other.excluded).collect(),
            cleared: iter::chain(self.cleared, other.cleared).collect(),
            copies: iter::chain(self.copies, other.copies).collect(),
            branches: iter::chain(self.branches, other.branches).collect(),
            former: iter::chain(self.former, other.former).collect(),
        }
    }

    pub fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let is_incomplete = !self.failures.is_empty() || self.former.iter().any(|former| former.failure.is_some());
        let unread = self.unread.into_iter().chain(self.former.into_iter().flat_map(|former| former.unread));
        is_incomplete.then_some(ArchiveError::Incomplete).into_iter().chain(unread.map(ArchiveError::from)).map(DeploymentError::from)
    }
}

fn described(archives: &[Archive]) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        archives.iter().try_for_each(|archive @ Archive { subject, captured, expiry, bytes, hold, .. }| {
            write!(out, "{subject}  {}  {captured}  {}  ", ArchiveId::from(archive), bytesize::ByteSize(*bytes))?;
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
                Ok(Contents::Postgres(DatabaseSnapshot { excluded, .. })) => excluded.iter().try_for_each(|extension| writeln!(out, "    comes without {extension}")),
                Ok(Contents::KeyValue(_) | Contents::Keys | Contents::Bucket(_) | Contents::Volume(_)) | Err(_) => Ok(()),
            }
        })
    })
}

impl fmt::Display for Backups {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", described(&self.archives))?;
        self.continuous.iter().try_for_each(|ServerArchive { instance, intervals, problems }| {
            intervals.iter().try_for_each(|RecoverableInterval { timeline, from, until, is_current, base_backups, .. }| {
                let end = if *is_current { ", and it goes on" } else { "" };
                writeln!(out, "{instance}  any moment from {from} until {until}{end}  timeline {timeline}  {} base backups", base_backups.len())
            })?;
            problems.iter().try_for_each(|problem| writeln!(out, "{instance}: {problem}"))
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}", ArchiveError::from(unread.clone())))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}: {}", failure.subject, failure.reason))?;
        self.cleared.iter().flat_map(|(owner, cleared)| cleared.iter().map(move |cleared| (owner, cleared))).try_for_each(|(owner, cleared)| writeln!(out, "{owner}: {cleared}"))?;
        self.copies.iter().try_for_each(|copy| writeln!(out, "{copy}"))?;
        self.branches.iter().try_for_each(|(instance, server)| writeln!(out, "New previews start from {server}, a branch with the sanitized archives of {instance}"))?;
        self.excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))?;
        self.former.iter().try_for_each(|FormerArchives { store, prefix, archives, unread, failure, is_continuous }| {
            writeln!(out, "In {store}, which the environment left:\n{}", described(archives))?;
            unread.iter().try_for_each(|unread| writeln!(out, "{}", ArchiveError::from(unread.clone())))?;
            failure.iter().try_for_each(|failure| writeln!(out, "{failure}"))?;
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

struct Archives<'project> {
    operator: Operator<'project>,
    named: &'project Environment,
    policy: zirbana::backups::Backups,
    repository: OnceCell<Repository>,
}

impl<'project> Archives<'project> {
    // --- [OPENING]

    async fn open(run: &Run, document: &'project Document, environment: &Name, host: &'project Host) -> Result<Self, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        let policy = named.backup.clone().ok_or_else(|| Site::from(&named.id).refuse("declares no backup destination"))?;
        Self::with(run, document, named, host, &Scope::Backup, policy).await
    }

    async fn every(run: &Run, document: &'project Document, environment: &Name, host: &'project Host, scope: &Scope<'_>) -> Result<Vec<Self>, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        let policies = Self::policies(run, document, named, host).await?;
        (!policies.is_empty()).ok_or_else(|| Site::from(&named.id).refuse("declares no backup destination and has left none"))?;
        stream::iter(policies).then(async |policy| Self::with(run, document, named, host, scope, policy).await).try_collect().await
    }

    async fn policies(run: &Run, document: &Document, named: &Environment, host: &Host) -> Result<Vec<zirbana::backups::Backups>, DeploymentError> {
        let state = run.bounded(async || Operator::connecting(run, document, Some(named), host).state().await).await?;
        Ok(named.backup.iter().chain(state.former_policies(named)).cloned().collect())
    }

    async fn resuming(run: &Run, document: &'project Document, environment: &Name, host: &'project Host, store: &Withheld<Store>) -> Result<Self, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        let known = Self::policies(run, document, named, host).await?.into_iter().find(|policy| Withheld::from(policy.store.clone()) == *store);
        let policy = known.unwrap_or_else(|| zirbana::backups::Backups { store: Store::clone(store), .. });
        Self::with(run, document, named, host, &Scope::Backup, policy).await
    }

    async fn at(run: &Run, document: &'project Document, environment: &Name, host: &'project Host, store: &Withheld<Store>) -> Result<Self, DeploymentError> {
        Self::reviewed(Self::every(run, document, environment, host, &Scope::Backup).await?, environment, store)
    }

    fn reviewed(stores: Vec<Self>, environment: &Name, store: &Withheld<Store>) -> Result<Self, DeploymentError> {
        let reviewed = stores.into_iter().find(|archives| Withheld::from(archives.policy.store.clone()) == *store);
        reviewed.ok_or_else(|| refused(environment, format_args!("its plan names {store}, which the definition no longer names and the environment has left nothing in. Plan it again")))
    }

    async fn holding(run: &Run, document: &'project Document, environment: &Name, host: &'project Host, selection: Option<(&Selector, &Selection)>) -> Result<Self, DeploymentError> {
        let stores = Self::every(run, document, environment, host, &Scope::Backup).await?;
        let finding = run.bounded(async || {
            let [first, _, ..] = stores.as_slice() else { return Ok(0) };
            let state = &first.operator.state().await?;
            let holding = stream::iter(stores.iter().enumerate()).then(async |(index, archives)| Ok::<_, DeploymentError>(archives.holds(state, selection).await?.then_some(index)));
            Ok::<_, DeploymentError>(pin!(holding.try_filter_map(async |found| Ok(found))).try_next().await?.unwrap_or_default())
        });
        let index = finding.await?;
        stores.into_iter().nth(index).ok_or_else(|| refused(environment, "has no archive store"))
    }

    async fn with(run: &Run, document: &'project Document, named: &'project Environment, host: &'project Host, scope: &Scope<'_>, policy: zirbana::backups::Backups) -> Result<Self, DeploymentError> {
        let mut operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
        distinct(named, &policy, &operator.accounts)?;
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
        Ok(Self { operator, named, policy, repository: OnceCell::new() })
    }

    // --- [FORMER_STORES]

    fn is_former(&self) -> bool { self.named.backup.as_ref() != Some(&self.policy) }

    async fn holds(&self, state: &Snapshot, selection: Option<(&Selector, &Selection)>) -> Result<bool, DeploymentError> {
        if !lost_machine::Awaited::of(state).is_empty() {
            return Ok(self.require_awaited(state).is_ok());
        }
        match selection {
            Some((selector, selection)) => Ok(self.repository().await?.select(&selector.subject(state), selection).await?.is_some()),
            None if self.is_former() => Ok(!self.repository().await?.list(None, Versions::Current).await?.archives.is_empty()),
            None => Ok(true),
        }
    }

    fn require_awaited(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        lost_machine::Awaited::of(state).is_at(&self.policy.store).ok_or_else(|| refused(&self.named.id, "restore from the archive store used to replace its machine"))
    }

    async fn forget_empty(&self, run: &Run, command: impl fmt::Display) -> Result<Option<Withheld<Store>>, DeploymentError> {
        if !self.is_former() || !run.bounded(async || self.is_empty().await).await? {
            return Ok(None);
        }
        let forgetting = self.operator.claimed(run, zirbana_state::Scope::write([environment_address()]).reading([Segment::Backup]), command, async |claim| {
            let is_empty = run.bounded(async || self.is_empty().await).await?;
            if is_empty {
                let forgetting = claim.update(|state| {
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
        let is_empty = async |folder| match self.deletion(folder).await?.list(None, Versions::All).await {
            Ok(Listing { archives, unread }) => Ok(archives.is_empty() && unread.is_empty()),
            Err(RepositoryError::Storage(gone)) if gone.kind() == ErrorKind::NotFound => Ok(true),
            Err(error) => Err(DeploymentError::from(error)),
        };
        Ok(is_empty(ArchiveFolder::Backups).await? && is_empty(ArchiveFolder::Sanitized).await? && self.is_unarchived().await?)
    }

    // --- [REPOSITORIES]

    async fn repository(&self) -> Result<&Repository, DeploymentError> {
        let Self { operator, named, policy, .. } = self;
        self.repository.get_or_try_init(async || repository(&operator.document.backend, named.id.name(), &policy.store, &operator.accounts).await).await
    }

    async fn finished(&self) {
        if let Some(repository) = self.repository.get() {
            repository.finished().await;
        }
    }

    async fn sanitized(&self) -> Result<Repository, DeploymentError> {
        let Self { operator, named, policy: zirbana::backups::Backups { store, .. }, .. } = self;
        repository_as(&operator.document.backend, named.id.name(), ArchiveFolder::Sanitized, store, store.credential_scope(), &operator.accounts).await
    }

    async fn deletion(&self, folder: ArchiveFolder) -> Result<Repository, DeploymentError> {
        let Self { operator, named, policy, .. } = self;
        let missing = || {
            if self.is_former() {
                refused(&policy.store, "the environment left it without `deletion`. Declare it again as `backup` with `deletion`, apply, and leave it then")
            } else {
                Site::from(&named.id).keys(&["backup", "deletion"]).refuse("deletion needs a credential separate from the archive writer").into()
            }
        };
        let deletion = policy.deletion.as_ref().ok_or_else(missing)?;
        repository_as(&operator.document.backend, named.id.name(), folder, &policy.store, Some(&deletion.credential), &operator.accounts).await
    }

    async fn read(&self, data: &Data, archive: &Archive) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let contents = archive.read_description::<Contents>()?;
        contents.require(data)?;
        Ok((contents, self.repository().await?.download(archive, NamedTempFile::new()?).await?))
    }

    async fn record(&self, run: &Run, (data, owner): (&Data, &Address), claim: &Claim, expiry: Expiry) -> Result<Archive, DeploymentError> {
        let Self { operator, named, policy, .. } = self;
        let (repository, state, address) = (self.repository().await?, claim.state(), &owner.child(Segment::Backup));
        let earlier = state.record(address).and_then(Record::open);
        OptionFuture::from(earlier.map(|earlier| settle((&operator.document.backend, named.id.name()), &operator.accounts, claim, address, earlier))).await.transpose()?;
        let captured = match data.shared(&state) {
            Some(volume) => Box::pin(shared::capture(run, operator, &state, volume)).await?,
            None => {
                let docker = data.docker(operator, &state).await?;
                data.open((&docker, &operator.project, operator.home()), &state, run.parallel).await?.capture(|_| false, drop).await?
            }
        };
        let subject = data.subject(&state);
        let submission = Submission { subject: subject.clone(), store: policy.store.clone() };
        let id = claim.record(address, |record| record.intend(address, Action::Run, work::continuity::Archive.into(), Some(submission.into()), claim.begun())).await??;
        let capture = Capture { subject: &subject, id, captured: captured.at, expiry, description: &captured.contents, file: captured.file.path(), retain_until: policy.lock.map(lock_end), .. };
        let archive = repository.save(capture).await?;
        let outputs = stored(repository, &archive);
        claim.record(address, |record| record.complete(outputs)).await?;
        Ok(archive)
    }
}

// --- [REVIEW]

impl Operator<'_> {
    pub(crate) async fn reviewed<T>(
        &self,
        run: &Run,
        scope: zirbana_state::Scope,
        command: impl fmt::Display,
        work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        Box::pin(recovery::go_on(run, self)).await?;
        let reviewing = self.overlapping(run, scope, command, async |review| {
            review.state().require_idle(&self.name(), None)?;
            work(review).await
        });
        reviewing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn refused(subject: impl fmt::Display, reason: impl fmt::Display) -> DeploymentError { DeploymentError::Destination { name: subject.to_string(), reason: reason.to_string() } }

// --- [SOURCES]

fn volumes(named: &Environment) -> impl Iterator<Item = Address> { named.volumes.iter().map(|volume| Address::from(&volume.id)) }

fn databases<'instances, P: ServicePlacement + 'instances>(instances: impl IntoIterator<Item = &'instances Instance<P>>) -> impl Iterator<Item = Database> {
    let data = instances.into_iter().flat_map(|instance| instance.shares.iter().filter_map(move |share| Data::of(instance, share)));
    data.filter_map(|data| if let Data::Database(database) = data { Some(database) } else { None })
}

fn borrowed(work: &Work) -> Option<&str> {
    match work {
        Work::Database(work::databases::Database { origin: Origin::Existing(name), .. }) | Work::Share(work::databases::Share { origin: Origin::Existing(name), .. }) => Some(name),
        _ => None,
    }
}

fn readers<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let server = state.services.address(instance);
    let reads = move |request: &Request<Infrastructure>| request.dependencies.contains(&server) && borrowed(&request.work) == Some(name);
    state.records.iter().filter(move |(_, record)| record.live().any(&reads)).map(|(address, _)| address)
}

// --- [BACKUP]

pub async fn backup(run: &Run, document: &Document, environment: &Name, host: &Host, selector: Option<&Selector>) -> Result<Backups, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    recovery::go_on(run, &archives.operator).await?;
    let state = run.bounded(async || archives.operator.state().await).await?;
    let lost = lost_machine::Awaited::of(&state);
    let instances = placement(document, archives.named, &state.native())?.resources.instances;
    let selected = sources(declared(&instances, volumes(archives.named))).into_iter().filter(|(data, _)| selector.is_none_or(|selector| selector.selects(data)));
    let (awaiting, data): (Vec<_>, BTreeMap<_, _>) = selected.partition_map(|(data, owners)| if lost.includes(&data) { Either::Left(data) } else { Either::Right((data, owners)) });
    let data = data.into_iter().filter(|(data, _)| data.covered(&state)).collect::<BTreeMap<_, _>>();
    (!data.is_empty()).ok_or_else(|| match (selector, awaiting.first()) {
        (_, Some(lost)) => refused(lost, "restore it on the replacement machine before archiving it"),
        (Some(Selector::Database(database)), None) => database.unmanaged(),
        (Some(Selector::Resource(resource)), None) => refused(resource, "choose a declared volume or self-hosted bucket"),
        (None, None) => Site::from(&archives.named.id).key("backup").refuse("covers no data on a machine").into(),
    })?;
    run.bounded(async || check_lock(archives.repository().await?, &archives.policy).await).await?;
    let excluded = selector.map_or_else(|| Coverage::of(&instances, archives.named, Some(&state)).excluded, |_| BTreeSet::new());
    let servers = data.keys().filter_map(|data| data.server(&state)).collect::<BTreeSet<_>>();
    let scope = zirbana_state::Scope::write(data.values().flatten()).reading(servers.iter().map(claimed));
    let saving = archives.operator.claimed(run, scope, format!("backup create {environment}"), async |claim| {
        let current = claim.state();
        current.require_idle(environment, None)?;
        let pending = lost_machine::Awaited::of(&current);
        data.keys()
            .all(|data| data.covered(&current) && !pending.includes(data))
            .ok_or_else(|| Site::from(&archives.named.id).key("backup").refuse("the affected data changed while waiting for its archive. Review the replacement and retry"))?;
        let sources = data.iter().filter_map(|(data, owners)| Some((data, data.subject(&current), owners.first()?))).collect::<Vec<_>>();
        let work = async |(source, _, owner): &(&Data, Subject, &Address)| archives.record(run, (source, owner), claim, Expiry::Never).await;
        Ok(Backups { excluded, ..each(run, sources.iter().map(|source| (source.0, &source.1, source)), work).await? })
    });
    let saved = run.settling(saving, archives.finished()).await?;
    recoverability::follow(run, document, archives.named, host).await;
    Ok(saved)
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
    let servers = sources.chunk_by(|(one, ..), (other, ..)| one.owner().is_none() && one.instance() == other.instance());
    let working = stream::iter(servers).map(async |server| stream::iter(server).then(async |(_, subject, source)| attributed(subject, source).await).try_collect::<Vec<_>>().await);
    let done = run.unlimited().bounded(async || working.buffered(run.parallel.get()).try_collect::<Vec<_>>().await).await?;
    let (archives, failures) = done.into_iter().flatten().partition_result();
    Ok(Backups { archives, failures, ..Backups::default() })
}

pub(crate) async fn settle(
    (backend, environment): (&Name, &Name),
    accounts: &Accounts,
    claim: &Claim,
    address: &Address,
    request: &Request<Infrastructure>,
) -> Result<Option<Outputs<Infrastructure>>, DeploymentError> {
    let submission = request.receipt.as_ref().and_then(work::continuity::Archive::receipt);
    let Submission { subject, store } = submission.ok_or_else(|| refused(address, "has no recorded destination"))?;
    let id = request.id;
    let asking = async {
        let storage = repository(backend, environment, store, accounts).await?;
        Ok::<_, DeploymentError>(storage.find(subject, &id.into()).await?.map(|archive| stored(&storage, &archive)))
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

fn stored(storage: &Repository, archive: &Archive) -> Outputs<Infrastructure> {
    let stored = StoredArchive { archive: storage.key(&archive.subject, archive.id), version: archive.version.clone() };
    work::continuity::Archive::complete(stored, ())
}

// --- [REPOSITORIES]

pub async fn list(run: &Run, document: &Document, environment: &Name, host: &Host, selector: Option<&Selector>, versions: Versions) -> Result<Backups, DeploymentError> {
    let stores = Archives::every(run, document, environment, host, &Scope::Backup).await?;
    let selects = |instance: &Name| match selector {
        None => true,
        Some(Selector::Database(database)) => *database.instance == *instance,
        Some(Selector::Resource(_)) => false,
    };
    let continuous = OptionFuture::from(stores.iter().find(|archives| !archives.is_former()).map(|archives| Box::pin(archiving::listed(run, &archives.operator, archives.named, selects))));
    let (copies, servers) = tokio::join!(listed_in(run, &stores, async |archives| listed(archives, selector, versions).await), continuous);
    let (copies, servers) = both(copies, servers.transpose())?;
    let (continuous, failures) = servers.unwrap_or_default();
    Ok(Backups { continuous, failures, ..copies })
}

pub(crate) async fn needed_images(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Vec<ArchivedImage>, DeploymentError> {
    let own = Box::pin(list(run, document, environment, host, None, Versions::Current));
    let sanitized = Box::pin(sanitized::list(run, document, environment, host, None, Versions::Current));
    let (own, sanitized) = tokio::join!(own, sanitized);
    let (own, sanitized) = both(own, sanitized)?;
    let found = own.beside(sanitized);
    let archives = found.archives.iter().chain(found.former.iter().flat_map(|former| &former.archives)).filter_map(|archive| {
        let image = archive.read_description::<Contents>().map(|contents| contents.image().and_then(Result::ok)).transpose()?;
        Some(image.map(|image| ArchivedImage { image, subject: archive.subject.to_string(), until: archive.captured }).map_err(DeploymentError::from))
    });
    let continuous = found.continuous.iter().flat_map(|server| server.intervals.iter().map(move |interval| (server, interval))).flat_map(|(server, interval)| {
        let images = interval.images.iter().filter_map(|image| image.parse::<Reference>().ok().filter(|image| image.digest().is_some()));
        images.map(move |image| Ok(ArchivedImage { image, subject: server.instance.to_string(), until: interval.until }))
    });
    let newest = DeploymentError::collected(archives.chain(continuous))?.into_iter().into_grouping_map_by(|named| (named.image.digest().map(str::to_owned), named.subject.clone()));
    let newest = newest.max_by_key(|_, named| named.until).into_values().sorted_by_cached_key(|named| (named.subject.clone(), named.until)).collect();
    DeploymentError::all(found.failures())?;
    Ok(newest)
}

pub(crate) async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Backups, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let Listing { archives, unread } = run.bounded(async || listed(&archives, None, Versions::Current).await).await?;
    Ok(Backups { archives, unread, ..Backups::default() })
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

async fn listed_in<'project>(run: &Run, stores: &[Archives<'project>], listing: impl AsyncFn(&Archives<'project>) -> Result<Listing, DeploymentError>) -> Result<Backups, DeploymentError> {
    let mut found = Backups::default();
    for archives in stores {
        let listed = run.bounded(async || listing(archives).await).await;
        if !archives.is_former() {
            Listing { archives: found.archives, unread: found.unread } = listed?;
            continue;
        }
        let (Listing { archives: held, unread }, failure) = match DeploymentError::contained(listed)? {
            Ok(listed) => (listed, None),
            Err(error) => (Listing { archives: Vec::new(), unread: Vec::new() }, Some(std::error::Report::new(error).to_string())),
        };
        let (store, is_continuous) = (archives.policy.store.clone().into(), archives.policy.continuous.is_some());
        let prefix = archive_prefix(&archives.operator.document.backend, archives.named.id.name());
        found.former.push(FormerArchives { store, prefix, archives: held, unread, failure, is_continuous });
    }
    Ok(found)
}

fn accounts(credentials: Option<BTreeMap<String, String>>) -> Accounts {
    let ambient = credentials.is_none();
    Secrets::new(credentials.into_iter().flatten().map(|(name, value)| (name, value.into())).collect(), ambient).accounts()
}

pub(crate) fn archive_prefix(backend: &Name, environment: &Name) -> String { format!("{backend}/{environment}/") }

async fn repository(backend: &Name, environment: &Name, store: &Store, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    repository_as(backend, environment, ArchiveFolder::Backups, store, store.credential_scope(), accounts).await
}

async fn repository_as(backend: &Name, environment: &Name, folder: ArchiveFolder, store: &Store, credential: Option<&VariableName>, accounts: &Accounts) -> Result<Repository, DeploymentError> {
    let archives = accounts.archive_store(store, credential).await?.ok_or_else(|| AccountError::Unavailable { target: store.to_string(), missing: "files, so it holds no archives" })?;
    Ok(Repository::new(archives, &format!("{}{folder}/", archive_prefix(backend, environment))))
}

pub(crate) async fn preflight(backend: &Name, named: &Environment, accounts: &Accounts) -> Result<(), DeploymentError> {
    let checking = named.backup.as_ref().filter(|policy| policy.lock.is_some() || policy.continuous.is_some() || policy.schedule.or(policy.sanitized).is_some()).map(async |policy| {
        distinct(named, policy, accounts)?;
        let writer = async {
            let storage = repository(backend, named.id.name(), &policy.store, accounts).await?;
            check_lock(&storage, policy).await
        };
        let deletion = policy
            .deletion
            .as_ref()
            .filter(|deletion| deletion.on.is_some())
            .map(|deletion| repository_as(backend, named.id.name(), ArchiveFolder::Backups, &policy.store, Some(&deletion.credential), accounts));
        let (writer, deletion) = tokio::join!(Box::pin(writer), OptionFuture::from(deletion));
        both(writer, deletion.transpose()).map(drop)
    });
    OptionFuture::from(checking).await.transpose().map(drop)
}

fn distinct(named: &Environment, policy: &zirbana::backups::Backups, accounts: &Accounts) -> Result<(), DeploymentError> {
    let is_shared = policy.deletion.as_ref().is_some_and(|deletion| Secret::from(&policy.store).shares_login(&accounts.credentials, &deletion.credential));
    (!is_shared).ok_or_else(|| Site::from(&named.id).keys(&["backup", "deletion", "credential"]).refuse("the archive writer and deletion worker use the same login").into())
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

pub use archiving::{PrunedServer, RecoverableInterval, ServerArchive};
pub use pruning::{Pruned, PrunedSubject, UnreachedSubject};
