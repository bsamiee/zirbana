use core::{fmt, num::NonZero};
use std::error::Report;
use std::fs::File;
use std::io::{self, ErrorKind, Seek};
use std::{collections::BTreeMap, sync::Arc};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal};

use crate::archives::{Archive, ArchiveId, Capture, Defect, Expiry, Listing, Selection, Subject, Unread};
use crate::journal::{Entry, Journal};
use crate::stores::{Creation, Hold, ObjectLock, ObjectVersion, Store, Upload, Versions, is_occupied};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FAILURES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("is missing. List the subject to select another one")]
    Missing,
    #[error("holds other contents, or another capture time, description or version. Save a new capture under a new ID")]
    Conflict,
    #[error("is damaged. Its contents have SHA-256 {} and not the saved digest. Restore another one", hex::encode(.actual))]
    Damaged { actual: [u8; 32] },
    #[error("is reserved by request {request}. Release it once nothing uses the archive")]
    Reserved { request: Uuid },
    #[error("has a deletion {request} without an outcome. Release it once its process has ended")]
    Deleting { request: Uuid },
    #[error("is kept by a hold {hold}. Delete it once the hold is gone")]
    Held { hold: Hold },
}

impl Problem {
    pub(crate) fn of(self, subject: &Subject, id: Uuid) -> RepositoryError { RepositoryError::Archive { subject: subject.clone(), id, problem: self } }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) {problem}")]
    Archive { subject: Subject, id: Uuid, problem: Problem },
    #[error("cannot read or write the description of the archive for `{subject}` ({id})")]
    Description { subject: Subject, id: Uuid, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("request {request} for `{subject}` was released. Start a new one")]
    Released { subject: Subject, request: Uuid },
    #[error("cannot end unfinished uploads for `{subject}`, so the next run tries again: {}", .failures.iter().map(|(id, source)| format!("{id}: {}", Report::new(source))).join("; "))]
    Unfinished { subject: Subject, failures: Vec<(Uuid, ProviderError)> },
    #[error("the archive {archive} for `{subject}` is past its retention and could not be deleted. The next run tries again")]
    Overdue { subject: Subject, archive: ArchiveId, source: Box<Self> },
    #[error("the run stopped before it was done with `{subject}`{}. The next run goes on there", left_behind(.archives))]
    Unreached { subject: Subject, archives: Vec<ArchiveId> },
    #[error("request {request} works on `{subject}`. Repeat this once it has ended, or after the term of its lease if its process died")]
    Leased { subject: Subject, request: Uuid },
    #[error("the lease on `{subject}` could not be renewed in time, so another request can work on it")]
    Lapsed { subject: Subject, source: Option<Box<Self>> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}

impl RepositoryError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Source(source) => source.kind(),
            Self::Storage(source) => source.kind(),
            Self::Overdue { source, .. } => source.kind(),
            Self::Unfinished { failures, .. } => failures.iter().map(|(_, source)| source.kind()).max_by_key(|kind| *kind == ErrorKind::PermissionDenied).unwrap_or(ErrorKind::Other),
            Self::Archive { problem: Problem::Deleting { .. } | Problem::Held { .. } | Problem::Reserved { .. }, .. } | Self::Leased { .. } | Self::Released { .. } | Self::Unreached { .. } =>
                ErrorKind::ResourceBusy,
            Self::Lapsed { .. } => ErrorKind::Interrupted,
            Self::Archive { problem: Problem::Missing, .. } => ErrorKind::NotFound,
            Self::Archive { problem: Problem::Conflict, .. } => ErrorKind::AlreadyExists,
            Self::Archive { problem: Problem::Damaged { .. }, .. } | Self::Description { .. } | Self::Unread(_) => ErrorKind::InvalidData,
        }
    }
}

impl From<Unread> for RepositoryError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}

// --- [REPOSITORY]

#[derive(Debug, Clone)]
pub struct Repository {
    pub(crate) store: Store,
    pub(crate) concurrency: NonZero<usize>,
    prefix: String,
    reads: Arc<Semaphore>,
}

impl Repository {
    #[must_use]
    pub fn new(store: Store, prefix: &str) -> Self {
        const CONCURRENCY: NonZero<usize> = NonZero::new(8).unwrap();
        let prefix = match prefix.trim_matches('/') {
            "" => String::new(),
            folder => format!("{folder}/"),
        };
        Self { store, concurrency: CONCURRENCY, prefix, reads: Arc::new(Semaphore::new(CONCURRENCY.get())) }
    }

    #[must_use]
    pub fn with_concurrency(self, concurrency: NonZero<usize>) -> Self { Self { concurrency, reads: Arc::new(Semaphore::new(concurrency.get())), ..self } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{id}", self.archive_prefix(subject)) }

    pub(crate) fn archive_prefix(&self, subject: &Subject) -> String { format!("{}{}", self.prefix, subject.object_prefix()) }

    fn journal_prefix(&self, subject: &Subject) -> String { format!("{}.journal/", self.archive_prefix(subject)) }

    pub(crate) fn parse_key(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    pub async fn finished(&self) { self.store.finished().await }

    // --- [DISCOVERY]

    pub async fn list(&self, subject: Option<&Subject>, versions: Versions) -> Result<Listing, RepositoryError> {
        let prefix = subject.map_or_else(|| self.prefix.clone(), |subject| self.archive_prefix(subject));
        let objects = self.store.backend.list(&prefix, versions).await?.into_iter();
        self.describe(objects.filter_map(|ObjectVersion { key, version, .. }| self.parse_key(&key).map(|(owner, id)| (owner, ArchiveId { id, version })))).await
    }

    pub(crate) async fn describe(&self, archives: impl IntoIterator<Item = (Subject, ArchiveId)>) -> Result<Listing, RepositoryError> {
        let reading = stream::iter(archives).map(async |(subject, archive)| {
            let _permit = self.reads.acquire().await;
            match self.find(&subject, &archive).await {
                Err(RepositoryError::Unread(unread)) => Ok(Some(Err(*unread))),
                answer => answer.map(|archive| archive.map(Ok)),
            }
        });
        Ok(reading.buffered(self.concurrency.get()).try_filter_map(async |object| Ok::<_, RepositoryError>(object)).try_collect::<Vec<_>>().await?.into_iter().collect())
    }

    pub async fn find(&self, subject: &Subject, archive: &ArchiveId) -> Result<Option<Archive>, RepositoryError> {
        let ArchiveId { id, version } = archive;
        match self.store.backend.find(&self.key(subject, *id), version.as_deref()).await {
            Err(refusal) => Err(Unread { subject: subject.clone(), id: *id, version: version.clone(), defect: Defect::undescribed(refusal)? }.into()),
            Ok(Some(object)) if version.is_some() && *version != object.version => Err(Problem::Conflict.of(subject, *id)),
            Ok(object) => object.map(|object| Archive::from_object(subject.clone(), *id, object)).transpose(),
        }
    }

    pub async fn select(&self, subject: &Subject, selection: &Selection) -> Result<Option<Archive>, RepositoryError> {
        match selection {
            Selection::Latest => self.list(Some(subject), Versions::Current).await?.latest(|archive| !matches!(archive.expiry, Expiry::At(_))),
            Selection::Exact(archive) => self.find(subject, archive).await?.ok_or_else(|| Problem::Missing.of(subject, archive.id)).map(Some),
        }
    }

    pub async fn refresh(&self, archive: &Archive) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, version, .. } = archive;
        let current = self.find(subject, &archive.into()).await?.ok_or_else(|| Problem::Missing.of(subject, *id))?;
        (current.version == *version && current.same_capture(archive)).then_some(current).ok_or_else(|| Problem::Conflict.of(subject, *id))
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, capture: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let Capture { subject, id, captured, expiry, description, file, content_type, retain_until } = capture;
        let key = self.key(subject, id);
        let retain_until = retain_until.map(|until| self.object_lock(&key).map(|_| whole_second(until))).transpose()?;
        let undescribed = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let description = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(undescribed)?;
        let source = file.to_owned();
        let (bytes, sha256) = spawn_blocking(move || digest(fs_err::File::open(source)?.file())).await.map_err(io::Error::from)??;
        let archive = Archive { subject: subject.clone(), id, captured, expiry, version: None, bytes, sha256, hold: retain_until.map(Hold::Until), description };

        let before = self.journal(subject).await?;
        let created = match before.archives.get(&id) {
            Some(_) => Ok(Creation::Exists),
            None => {
                before.require_vacant(id)?;
                self.store.backend.create(&key, Upload { file, content_type, metadata: archive.metadata()?, retain_until }, &self.store.uploads).await
            }
        };
        let saved = match created {
            Ok(Creation::Stored { version }) => Archive { version, ..archive },
            Ok(Creation::Exists) => self.adopt(archive, None).await?,
            Err(failure) if failure.is_rejected() && !is_occupied(&failure) => return Err(failure.into()),
            Err(failure) => self.adopt(archive, Some(failure)).await?,
        };
        let after = self.journal(subject).await?;
        after.require_present(&ArchiveId::from(&saved))?;
        match after.archives.get(&id) {
            None => Err(Problem::Missing.of(subject, id)),
            Some(_) if after.deletions(id).is_subset(&before.deletions(id)) => Ok(saved),
            Some(_) => self.refresh(&saved).await,
        }
    }

    async fn adopt(&self, archive: Archive, failure: Option<ProviderError>) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, .. } = &archive;
        let object = match (self.store.backend.find(&self.key(subject, *id), None).await, failure) {
            (Ok(Some(object)), _) => object,
            (_, Some(failure)) | (Err(failure), None) => return Err(failure.into()),
            (Ok(None), None) => return Err(Problem::Missing.of(subject, *id)),
        };
        let stored = Archive::from_object(subject.clone(), *id, object).ok().filter(|stored| stored.same_capture(&archive));
        let stored = stored.ok_or_else(|| Problem::Conflict.of(subject, *id))?;
        drop(self.download(&stored, NamedTempFile::new()?).await?);
        match archive.hold {
            Some(Hold::Until(until)) => self.extend(stored, until).await,
            Some(Hold::Indefinite) | None => Ok(stored),
        }
    }

    pub async fn download(&self, archive: &Archive, file: NamedTempFile) -> Result<NamedTempFile, RepositoryError> {
        let Archive { subject, id, version, bytes, sha256, .. } = archive;
        file.as_file().set_len(0)?;
        self.store.backend.download(&self.key(subject, *id), version.as_deref(), file.reopen()?).await?.ok_or_else(|| Problem::Missing.of(subject, *id))?;
        let (file, contents) = spawn_blocking(move || digest(file.as_file()).map(|contents| (file, contents))).await.map_err(io::Error::from)??;
        match contents {
            (_, actual) if actual != *sha256 => Err(Problem::Damaged { actual }.of(subject, *id)),
            (length, _) if length != *bytes => Err(Problem::Conflict.of(subject, *id)),
            _ => Ok(file),
        }
    }

    // --- [LOCKS]

    pub async fn has_object_lock(&self) -> Result<bool, ProviderError> {
        match self.store.backend.object_lock() {
            Some(lock) => lock.is_enabled().await,
            None => Ok(false),
        }
    }

    pub async fn retain_until(&self, archive: &Archive, until: Timestamp) -> Result<Archive, RepositoryError> { self.extend(self.refresh(archive).await?, whole_second(until)).await }

    async fn extend(&self, archive: Archive, until: Timestamp) -> Result<Archive, RepositoryError> {
        let key = self.key(&archive.subject, archive.id);
        self.object_lock(&key)?.retain_until(&key, archive.version.as_deref(), until).await?;
        Ok(Archive { hold: archive.hold.max(Some(Hold::Until(until))), ..archive })
    }

    fn object_lock(&self, key: &str) -> Result<&dyn ObjectLock, ProviderError> {
        let Store { backend, .. } = &self.store;
        backend.object_lock().ok_or_else(|| backend.provider().refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")))
    }

    // --- [JOURNAL]

    pub(crate) async fn journal(&self, subject: &Subject) -> Result<Journal, ProviderError> {
        let entries = self.entries(subject).await?.into_iter().map(|(entry, _)| entry).collect();
        Ok(Journal::new(subject.clone(), self.arrivals(subject).await?, entries))
    }

    pub(crate) async fn arrivals(&self, subject: &Subject) -> Result<BTreeMap<Uuid, Timestamp>, ProviderError> {
        let archives = self.store.backend.list(&self.archive_prefix(subject), Versions::Current).await?;
        Ok(archives.iter().filter_map(|archive| self.parse_key(&archive.key).map(|(_, id)| (id, archive.received))).collect())
    }

    pub(crate) async fn entries(&self, subject: &Subject) -> Result<Vec<(Entry, Timestamp)>, ProviderError> {
        let prefix = self.journal_prefix(subject);
        let objects = self.store.backend.list(&prefix, Versions::Current).await?;
        Ok(objects.iter().filter_map(|object| Some((Entry::parse(object.key.strip_prefix(&prefix)?)?, object.received))).collect())
    }

    pub(crate) async fn announce(&self, subject: &Subject, entry: &Entry) -> Result<Journal, RepositoryError> {
        self.write(subject, entry).await?;
        let journal = self.journal(subject).await?;
        journal.contains(entry).ok_or_else(|| self.lagging(subject, entry))?;
        journal.admit(entry).map(|()| journal)
    }

    pub(crate) fn lagging(&self, subject: &Subject, entry: &Entry) -> ProviderError {
        ProviderError::Unusable { provider: self.store.backend.provider(), defect: "a listing without an object it had already stored", resource: self.entry_key(subject, entry) }
    }

    fn entry_key(&self, subject: &Subject, entry: &Entry) -> String { format!("{}{entry}", self.journal_prefix(subject)) }

    pub(crate) async fn write(&self, subject: &Subject, entry: &Entry) -> Result<(), ProviderError> { self.store.backend.create_empty(&self.entry_key(subject, entry), &self.store.uploads).await }

    pub(crate) async fn erase(&self, subject: &Subject, entries: &[Entry]) -> Result<(), ProviderError> {
        stream::iter(entries).then(async |entry| self.store.backend.remove(&self.entry_key(subject, entry), None).await.map(drop)).try_collect().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn left_behind(archives: &[ArchiveId]) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match archives {
        [] => Ok(()),
        archives => write!(formatter, ", and left {} past their retention", archives.iter().format(", ")),
    })
}

fn digest(mut file: &File) -> io::Result<(u64, [u8; 32])> {
    file.rewind()?;
    let sha256 = zirbana_filesystem::digest(file)?;
    let bytes = file.stream_position()?;
    file.rewind()?;
    Ok((bytes, sha256))
}

fn whole_second(until: Timestamp) -> Timestamp { until.round(TimestampRound::new().smallest(Unit::Second).mode(RoundMode::Ceil)).unwrap_or(until) }
