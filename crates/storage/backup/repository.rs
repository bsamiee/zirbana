use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;
use std::fs::File;
use std::io::{self, ErrorKind, Seek};
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::{sync::Semaphore, task::spawn_blocking, time::Instant};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Status};

use crate::archives::{Archive, ArchiveId, Capture, Expiry, Listing, Selection, Subject, Unread};
use crate::errors::{Problem, RepositoryError};
use crate::journal::Journal;
use crate::keys::{Entry, Item, Keys};
use crate::rehearsal::{Download, elapsed};
use crate::retention::ABANDONED;
use crate::stores::{Backend, Hold, ObjectVersion, Store, Upload, Versions, is_occupied, occupied};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Repository {
    pub(crate) store: Arc<dyn Backend>,
    pub(crate) concurrency: NonZero<usize>,
    pub(crate) keys: Keys,
    reads: Arc<Semaphore>,
}

impl Repository {
    pub fn new(Store(store): Store, prefix: &str) -> Self {
        const CONCURRENCY: NonZero<usize> = NonZero::new(8).unwrap();
        Self { store, concurrency: CONCURRENCY, keys: Keys::new(prefix), reads: Arc::new(Semaphore::new(CONCURRENCY.get())) }
    }

    pub fn with_concurrency(self, concurrency: NonZero<usize>) -> Self { Self { concurrency, reads: Arc::new(Semaphore::new(concurrency.get())), ..self } }

    pub fn key(&self, subject: &Subject, id: Uuid) -> String { self.keys.address(subject, &id) }

    // --- [DISCOVERY]

    pub async fn subjects(&self, versions: Versions) -> Result<BTreeSet<Subject>, RepositoryError> {
        match self.archives(&self.keys.prefix, versions).await {
            Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
            archives => Ok(archives?.into_iter().map(|(subject, _)| subject).collect()),
        }
    }

    pub async fn list(&self, subject: Option<&Subject>, versions: Versions) -> Result<Listing, RepositoryError> {
        let prefix = subject.map_or_else(|| self.keys.prefix.clone(), |subject| self.keys.address(subject, &""));
        self.describe(self.archives(&prefix, versions).await?).await
    }

    pub async fn find(&self, subject: &Subject, selection: &Selection) -> Result<Option<Archive>, RepositoryError> {
        match selection {
            Selection::Latest => self.list(Some(subject), Versions::Current).await?.latest(|archive| !matches!(archive.expiry, Expiry::At(_))),
            Selection::Exact(id) => self.read(subject, id).await,
        }
    }

    pub async fn refresh(&self, archive: &Archive) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, .. } = archive;
        let current = self.read(subject, id).await?.ok_or_else(|| Problem::Missing.of(subject, id.uuid))?;
        current.is_same_copy(archive).then_some(current).ok_or_else(|| Problem::Conflict.of(subject, id.uuid))
    }

    pub(crate) async fn describe(&self, archives: impl IntoIterator<Item = (Subject, ArchiveId)>) -> Result<Listing, RepositoryError> {
        let reading = stream::iter(archives).map(async |(subject, id)| {
            let _permit = self.reads.acquire().await;
            match self.read(&subject, &id).await {
                Err(RepositoryError::Unread(unread)) => Ok(Some(Err(*unread))),
                answer => answer.map(|archive| archive.map(Ok)),
            }
        });
        Ok(reading.buffered(self.concurrency.get()).try_filter_map(async |object| Ok::<_, RepositoryError>(object)).try_collect::<Vec<_>>().await?.into_iter().collect())
    }

    pub(crate) async fn read(&self, subject: &Subject, id: &ArchiveId) -> Result<Option<Archive>, RepositoryError> {
        match self.store.find(&self.key(subject, id.uuid), id.version.as_deref()).await {
            Err(refusal) if refusal.status().is_final() || refusal.status() == Status::Unreadable => {
                let reason = format!("the store refuses to describe it: {}. Check what the login may read, as the archive can be whole", Report::new(refusal));
                Err(Unread { subject: subject.clone(), id: id.clone(), bytes: None, hold: None, reason }.into())
            }
            Ok(Some(object)) if id.version.is_some() && id.version != object.version => Err(Problem::Conflict.of(subject, id.uuid)),
            described => described?.map(|object| Archive::from_object(subject.clone(), id.uuid, object)).transpose(),
        }
    }

    async fn archives(&self, prefix: &str, versions: Versions) -> Result<Vec<(Subject, ArchiveId)>, ProviderError> {
        let archives = self.store.list(prefix, versions).await?.into_iter().filter_map(|ObjectVersion { key, version, .. }| match self.keys.parse(&key)? {
            (subject, Item::Archive(uuid)) => Some((subject, ArchiveId { uuid, version })),
            (_, Item::Entry(_)) => None,
        });
        Ok(archives.collect())
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, capture: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let Capture { subject, id, captured, expiry, description, file, content_type, retain_until } = capture;
        let retain_until = retain_until.map(whole_second);
        let undescribed = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let description = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(undescribed)?;
        let stored = self.journal(subject).await?;
        stored.require_vacant(id)?;
        let (bytes, sha256) = digest(fs_err::File::open(file)?.into_parts().0).await?;
        let archive = Archive { subject: subject.clone(), id: id.into(), captured, expiry, bytes, sha256, hold: retain_until.map(Hold::Until), description };

        let created = if stored.archives.contains_key(&id) {
            Err(occupied(self.store.provider()))
        } else {
            self.store.create(&self.key(subject, id), Upload { file, bytes, content_type, record: Some(archive.record()?), retain_until }).await
        };
        let saved = match created {
            Ok(version) => Archive { id: ArchiveId { uuid: id, version }, ..archive },
            Err(failure) if failure.is_rejected() && !is_occupied(&failure) => return Err(failure.into()),
            Err(failure) => self.adopt(archive, failure).await?,
        };
        let journal = self.journal(subject).await?;
        journal.require_present(&saved.id)?;
        let is_untouched = journal.archives.contains_key(&id) && !journal.entries.keys().filter_map(|entry| entry.event.deleted()).any(|deleted| deleted.uuid == id);
        let saved = if is_untouched { saved } else { self.refresh(&saved).await? };
        drop(self.discard_unfinished(&journal, ABANDONED).await);
        Ok(saved)
    }

    pub async fn download(&self, archive: &Archive, file: NamedTempFile) -> Result<Download, RepositoryError> {
        let (began, Archive { subject, id, bytes, sha256, .. }) = (Instant::now(), archive);
        let mut contents = file.as_file();
        contents.set_len(0).and_then(|()| contents.rewind())?;
        self.store.download(&self.key(subject, id.uuid), id.version.as_deref(), file.reopen()?).await?.ok_or_else(|| Problem::Missing.of(subject, id.uuid))?;
        match digest(file.reopen()?).await? {
            (_, actual) if actual != *sha256 => Err(Problem::Damaged { actual }.of(subject, id.uuid)),
            (length, _) if length != *bytes => Err(Problem::Conflict.of(subject, id.uuid)),
            _ => Ok(Download { file, archive: archive.clone(), took: elapsed(began) }),
        }
    }

    async fn adopt(&self, archive: Archive, failure: ProviderError) -> Result<Archive, RepositoryError> {
        let stored = match self.read(&archive.subject, &archive.id).await {
            Ok(Some(stored)) => stored,
            Err(unread) if failure.is_rejected() => return Err(unread),
            Ok(None) | Err(_) => return Err(failure.into()),
        };
        let expected = Archive { id: stored.id.clone(), ..archive };
        stored.is_same_copy(&expected).ok_or_else(|| Problem::Conflict.of(&expected.subject, expected.id.uuid))?;
        drop(self.download(&stored, NamedTempFile::new()?).await?);
        match expected.hold {
            Some(Hold::Until(until)) => self.extend(stored, until).await,
            Some(Hold::Indefinite) | None => Ok(stored),
        }
    }

    // --- [LOCKS]

    pub async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.store.has_object_lock().await }

    pub async fn retain_until(&self, archive: &Archive, until: Timestamp) -> Result<Archive, RepositoryError> { self.extend(self.refresh(archive).await?, whole_second(until)).await }

    async fn extend(&self, archive: Archive, until: Timestamp) -> Result<Archive, RepositoryError> {
        self.store.retain_until(&self.key(&archive.subject, archive.id.uuid), archive.id.version.as_deref(), until).await?;
        Ok(Archive { hold: archive.hold.max(Some(Hold::Until(until))), ..archive })
    }

    // --- [JOURNAL]

    pub(crate) async fn journal(&self, subject: &Subject) -> Result<Journal, ProviderError> {
        let objects = self.store.list(&self.keys.address(subject, &""), Versions::Current).await?;
        Ok(Journal::new(subject.clone(), objects.into_iter().filter_map(|ObjectVersion { key, received, .. }| self.keys.parse(&key).map(|(_, item)| (item, received)))))
    }

    pub(crate) async fn announce(&self, subject: &Subject, entry: &Entry) -> Result<(Journal, Timestamp), RepositoryError> {
        self.write(subject, entry).await?;
        let journal = self.journal(subject).await?;
        let lagging = || ProviderError::Unusable { provider: self.store.provider(), defect: "a listing without an object it had already stored", resource: self.keys.address(subject, entry) };
        let received = *journal.entries.get(entry).ok_or_else(lagging)?;
        (!journal.closed.contains(&entry.request)).ok_or_else(|| RepositoryError::Released { subject: subject.clone(), request: entry.request })?;
        Ok((journal, received))
    }

    pub(crate) async fn record(&self, archive: &Archive, entry: &Entry) -> Result<(), RepositoryError> {
        let (journal, _) = self.announce(&archive.subject, entry).await?;
        journal.require_present(&archive.id)?;
        self.refresh(archive).await.map(drop)
    }

    pub(crate) async fn write(&self, subject: &Subject, entry: &Entry) -> Result<(), RepositoryError> {
        let empty = NamedTempFile::new()?;
        let upload = Upload { file: empty.path(), bytes: 0, content_type: "application/octet-stream", record: None, retain_until: None };
        match self.store.create(&self.keys.address(subject, entry), upload).await {
            Err(refusal) if !is_occupied(&refusal) => Err(refusal.into()),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    pub(crate) async fn erase(&self, subject: &Subject, entries: &[Entry]) -> Result<(), ProviderError> {
        stream::iter(entries).then(async |entry| self.store.remove(&self.keys.address(subject, entry), None).await).try_collect().await
    }

    // --- [CLEANUP]

    pub async fn finished(&self) { self.store.finished().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn digest(file: File) -> io::Result<(u64, [u8; 32])> { spawn_blocking(move || Ok((file.metadata()?.len(), zirbana_filesystem::digest(file)?))).await? }

fn whole_second(until: Timestamp) -> Timestamp { until.round(TimestampRound::new().smallest(Unit::Second).mode(RoundMode::Ceil)).unwrap_or(until) }
