use core::{convert::identity, num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, ErrorKind, Seek};
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, ArchiveId, Capture, Defect, Expiry, Listing, Selection, Subject, Unread};
use crate::errors::{Problem, RepositoryError};
use crate::journal::{Entry, Journal};
use crate::stores::{Backend, Hold, ObjectVersion, Store, Upload, Versions, is_occupied, occupied};

// --- [VALUES] --------------------------------------------------------------------------

const ABANDONED: Duration = Duration::from_hours(7 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Repository {
    pub(crate) store: Arc<dyn Backend>,
    pub(crate) concurrency: NonZero<usize>,
    prefix: String,
    reads: Arc<Semaphore>,
}

impl Repository {
    pub fn new(Store(store): Store, prefix: &str) -> Self {
        const CONCURRENCY: NonZero<usize> = NonZero::new(8).unwrap();
        let prefix = match prefix.trim_matches('/') {
            "" => String::new(),
            folder => format!("{folder}/"),
        };
        Self { store, concurrency: CONCURRENCY, prefix, reads: Arc::new(Semaphore::new(CONCURRENCY.get())) }
    }

    pub fn with_concurrency(self, concurrency: NonZero<usize>) -> Self { Self { concurrency, reads: Arc::new(Semaphore::new(concurrency.get())), ..self } }

    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{id}", self.archive_prefix(subject)) }

    pub(crate) fn archive_prefix(&self, subject: &Subject) -> String { format!("{}{}", self.prefix, subject.object_prefix()) }

    fn journal_prefix(&self, subject: &Subject) -> String { format!("{}.journal/", self.archive_prefix(subject)) }

    pub(crate) fn parse_key(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    pub async fn finished(&self) { self.store.finished().await }

    // --- [DISCOVERY]

    pub async fn subjects(&self, versions: Versions) -> Result<BTreeSet<Subject>, RepositoryError> {
        match self.store.list(&self.prefix, versions).await {
            Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
            listed => Ok(listed?.iter().filter_map(|object| self.parse_key(&object.key)).map(|(subject, _)| subject).collect()),
        }
    }

    pub async fn list(&self, subject: Option<&Subject>, versions: Versions) -> Result<Listing, RepositoryError> {
        let prefix = subject.map_or_else(|| self.prefix.clone(), |subject| self.archive_prefix(subject));
        let objects = self.store.list(&prefix, versions).await?.into_iter();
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
        match self.store.find(&self.key(subject, *id), version.as_deref()).await {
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
        let Archive { subject, id, .. } = archive;
        let current = self.find(subject, &archive.into()).await?.ok_or_else(|| Problem::Missing.of(subject, *id))?;
        current.is_same_copy(archive).then_some(current).ok_or_else(|| Problem::Conflict.of(subject, *id))
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, capture: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let Capture { subject, id, captured, expiry, description, file, content_type, retain_until } = capture;
        let retain_until = retain_until.map(whole_second);
        let undescribed = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let description = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(undescribed)?;
        let source = file.to_owned();
        let (bytes, sha256) = spawn_blocking(move || digest(fs_err::File::open(source)?.file())).await.map_err(io::Error::from)??;
        let archive = Archive { subject: subject.clone(), id, captured, expiry, version: None, bytes, sha256, hold: retain_until.map(Hold::Until), description };

        let before = self.journal(subject).await?;
        let created = if before.archives.contains_key(&id) {
            Err(occupied(self.store.provider()))
        } else {
            before.refuse_deleted(id, |deleted| *deleted == ArchiveId::from(id))?;
            self.store.create(&self.key(subject, id), Upload { file, bytes, content_type, metadata: archive.metadata()?, retain_until }).await
        };
        let saved = match created {
            Ok(version) => Archive { version, ..archive },
            Err(failure) if failure.is_rejected() && !is_occupied(&failure) => return Err(failure.into()),
            Err(failure) => self.adopt(archive, failure).await?,
        };
        let after = self.journal(subject).await?;
        after.require_present(&ArchiveId::from(&saved))?;
        let saved = if after.archives.contains_key(&id) && !after.has_deleted(id) { saved } else { self.refresh(&saved).await? };
        drop(self.discard_unfinished(&after, Timestamp::now().checked_sub(ABANDONED).unwrap_or(Timestamp::MIN)).await);
        Ok(saved)
    }

    async fn adopt(&self, archive: Archive, failure: ProviderError) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, .. } = &archive;
        let object = match self.store.find(&self.key(subject, *id), None).await {
            Ok(Some(object)) => object,
            Err(unread) if failure.is_rejected() => return Err(unread.into()),
            Ok(None) | Err(_) => return Err(failure.into()),
        };
        let expected = Archive { version: object.version.clone(), ..archive.clone() };
        let stored = Archive::from_object(subject.clone(), *id, object).ok().filter(|stored| stored.is_same_copy(&expected));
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
        self.store.download(&self.key(subject, *id), version.as_deref(), file.reopen()?).await?.ok_or_else(|| Problem::Missing.of(subject, *id))?;
        let (file, contents) = spawn_blocking(move || digest(file.as_file()).map(|contents| (file, contents))).await.map_err(io::Error::from)??;
        match contents {
            (_, actual) if actual != *sha256 => Err(Problem::Damaged { actual }.of(subject, *id)),
            (length, _) if length != *bytes => Err(Problem::Conflict.of(subject, *id)),
            _ => Ok(file),
        }
    }

    // --- [LOCKS]

    pub async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.store.has_object_lock().await }

    pub async fn retain_until(&self, archive: &Archive, until: Timestamp) -> Result<Archive, RepositoryError> { self.extend(self.refresh(archive).await?, whole_second(until)).await }

    async fn extend(&self, archive: Archive, until: Timestamp) -> Result<Archive, RepositoryError> {
        self.store.retain_until(&self.key(&archive.subject, archive.id), archive.version.as_deref(), until).await?;
        Ok(Archive { hold: archive.hold.max(Some(Hold::Until(until))), ..archive })
    }

    // --- [JOURNAL]

    pub(crate) async fn journal(&self, subject: &Subject) -> Result<Journal, ProviderError> {
        let prefix = self.journal_prefix(subject);
        let objects = self.store.list(&self.archive_prefix(subject), Versions::Current).await?.into_iter();
        let objects = objects.filter_map(|ObjectVersion { key, received, .. }| match key.strip_prefix(&prefix) {
            Some(entry) => Some(Either::Left((Entry::parse(entry)?, received))),
            None => self.parse_key(&key).map(|(_, id)| Either::Right((id, received))),
        });
        let (entries, archives) = objects.partition_map(identity);
        Ok(Journal { subject: subject.clone(), archives, entries })
    }

    pub(crate) async fn announce(&self, subject: &Subject, entry: &Entry) -> Result<Journal, RepositoryError> {
        self.write(subject, entry).await?;
        let journal = self.journal(subject).await?;
        let lagging = || ProviderError::Unusable { provider: self.store.provider(), defect: "a listing without an object it had already stored", resource: self.entry_key(subject, entry) };
        journal.admit(entry, *journal.entries.get(entry).ok_or_else(lagging)?).map(|()| journal)
    }

    fn entry_key(&self, subject: &Subject, entry: &Entry) -> String { format!("{}{entry}", self.journal_prefix(subject)) }

    pub(crate) async fn write(&self, subject: &Subject, entry: &Entry) -> Result<(), ProviderError> { self.store.create_empty(&self.entry_key(subject, entry)).await }

    pub(crate) async fn erase(&self, subject: &Subject, entries: &[Entry]) -> Result<(), ProviderError> {
        stream::iter(entries).then(async |entry| self.store.remove(&self.entry_key(subject, entry), None).await).try_collect().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn digest(mut file: &File) -> io::Result<(u64, [u8; 32])> {
    file.rewind()?;
    let sha256 = zirbana_filesystem::digest(file)?;
    let bytes = file.stream_position()?;
    file.rewind()?;
    Ok((bytes, sha256))
}

fn whole_second(until: Timestamp) -> Timestamp { until.round(TimestampRound::new().smallest(Unit::Second).mode(RoundMode::Ceil)).unwrap_or(until) }
