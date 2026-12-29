use core::num::NonZero;
use std::fs::File;
use std::io::{self, Seek};
use std::{error::Report, sync::Arc};

use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_object_storage::transfers::Uploaded;

use crate::archives::{Archive, Capture, Defect, Listing, Subject, Unread};
use crate::journal::{Entry, Journal, Revision};
use crate::stores::{Backend, Hold, Store, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) is missing")]
    Missing { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) already holds other contents, another capture time or another description")]
    Conflict { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) is damaged. Its contents have SHA-256 {found}, and {expected} was saved")]
    Damaged { subject: Subject, id: Uuid, expected: String, found: String },
    #[error("cannot read or write the description of the archive for `{subject}` ({id})")]
    Description { subject: Subject, id: Uuid, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the description of the archive for `{subject}` ({id}) takes {bytes} bytes of metadata, and the store holds {limit}")]
    Oversized { subject: Subject, id: Uuid, bytes: usize, limit: usize },
    #[error("request {request} keeps the archive for `{subject}` ({id}). Release it once nothing uses the archive")]
    Reserved { subject: Subject, id: Uuid, request: Uuid },
    #[error("deletion {request} of the archive for `{subject}` ({id}) has no outcome yet. Release it once its process has ended")]
    Deleting { subject: Subject, id: Uuid, request: Uuid },
    #[error("request {request} for `{subject}` was released. Start a new one")]
    Released { subject: Subject, request: Uuid },
    #[error("a hold {hold} keeps the archive for `{subject}` ({id})")]
    Held { subject: Subject, id: Uuid, hold: Hold },
    #[error("cannot end unfinished uploads for `{subject}`: {}", .failures.iter().map(|(id, source)| format!("{id}: {}", Report::new(source))).join("; "))]
    Unfinished { subject: Subject, failures: Vec<(Uuid, ProviderError)> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}

impl From<Unread> for RepositoryError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versions {
    Current,
    All,
}

#[derive(Debug, Clone)]
pub struct Repository {
    pub(crate) store: Arc<dyn Backend>,
    prefix: String,
}

impl Repository {
    #[must_use]
    #[expect(clippy::needless_pass_by_value, reason = "callers format the prefix and have no other use for it")]
    pub fn new(Store(store): Store, prefix: String) -> Self {
        let prefix = match prefix.trim_matches('/') {
            "" => String::new(),
            folder => format!("{folder}/"),
        };
        Self { store, prefix }
    }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{id}", self.archive_prefix(subject)) }

    fn archive_prefix(&self, subject: &Subject) -> String { format!("{}{}", self.prefix, subject.object_prefix()) }

    fn journal_prefix(&self, subject: &Subject) -> String { format!("{}.journal/", self.archive_prefix(subject)) }

    fn parse_key(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    pub async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.store.has_object_lock().await }

    #[must_use]
    pub fn can_discard_unfinished(&self) -> bool { self.store.can_discard_unfinished() }

    // --- [DISCOVERY]

    pub async fn list(&self, subject: Option<&Subject>, versions: Versions, concurrency: NonZero<usize>) -> Result<Listing, RepositoryError> {
        let prefix = subject.map_or_else(|| self.prefix.clone(), |subject| self.archive_prefix(subject));
        let objects = match versions {
            Versions::Current => self.store.list(&prefix).await?.into_iter().map(|(key, _)| (key, None)).collect(),
            Versions::All => self.store.versions(&prefix).await?,
        };
        self.describe(objects.into_iter().filter_map(|(key, version)| self.parse_key(&key).map(|(owner, id)| (owner, id, version))), concurrency).await
    }

    pub(crate) async fn describe(&self, copies: impl IntoIterator<Item = (Subject, Uuid, Option<String>)>, concurrency: NonZero<usize>) -> Result<Listing, RepositoryError> {
        let reading = stream::iter(copies).map(async |(subject, id, version)| match self.find(&subject, id, version.as_deref()).await {
            Err(RepositoryError::Unread(unread)) => Ok(Some(Err(*unread))),
            answer => answer.map(|archive| archive.map(Ok)),
        });
        Ok(reading.buffered(concurrency.get()).try_filter_map(async |object| Ok::<_, RepositoryError>(object)).try_collect::<Vec<_>>().await?.into_iter().collect())
    }

    pub async fn find(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<Option<Archive>, RepositoryError> {
        match self.store.find(&self.key(subject, id), version).await {
            Err(refusal) if refusal.status().is_some_and(|status| matches!(status.as_u16(), 400..=407 | 409..=428 | 430..=499)) || matches!(refusal, ProviderError::Unusable { .. }) =>
                Err(Unread { subject: subject.clone(), id, version: version.map(str::to_owned), defect: Defect::Undescribed { refusal: Arc::new(refusal) } }.into()),
            Ok(Some(object)) if version.is_some() && version != object.version.as_deref() => Err(RepositoryError::Conflict { subject: subject.clone(), id }),
            answer => answer?.map(|object| Archive::from_object(subject.clone(), id, object)).transpose(),
        }
    }

    pub async fn refresh(&self, archive: &Archive) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, version, .. } = archive;
        let current = self.find(subject, *id, version.as_deref()).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        (current.version == *version && current.same_capture(archive)).then_some(current).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, capture: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let Capture { subject, id, captured, expiry, description, file, content_type, retain_until } = capture;
        let undescribed = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let description = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(undescribed)?;
        let source = file.to_owned();
        let (bytes, sha256) = spawn_blocking(move || digest(fs_err::File::open(source)?.file())).await.map_err(io::Error::from)??;
        let archive = Archive { subject: subject.clone(), id, captured, expiry, version: None, bytes, sha256, hold: retain_until.map(Hold::Until), description };

        let metadata = archive.metadata()?;
        let (size, limit) = (metadata.iter().map(|(name, text)| name.len() + text.len()).sum::<usize>(), self.store.metadata_limit());
        (size <= limit).ok_or_else(|| RepositoryError::Oversized { subject: subject.clone(), id, bytes: size, limit })?;

        let before = self.journal(subject).await?;
        let uploaded = match before.archives.get(&id) {
            Some(_) => Ok(Uploaded::Held),
            None => {
                before.require_kept(Revision::unwritten(id))?;
                self.store.create(&self.key(subject, id), Upload { file, content_type, metadata: &metadata, retain_until }).await
            }
        };
        let saved = match uploaded {
            Ok(Uploaded::Stored { version }) => Archive { version, ..archive },
            Ok(Uploaded::Held) => self.adopt(archive, None).await?,
            Err(failure) if failure.is_rejected() && failure.status() != Some(StatusCode::CONFLICT) => return Err(failure.into()),
            Err(failure) => self.adopt(archive, Some(failure)).await?,
        };
        let after = self.journal(subject).await?;
        after.require_kept(saved.revision())?;
        match after.archives.get(&id) {
            None => Err(RepositoryError::Missing { subject: subject.clone(), id }),
            Some(_) if after.deletion_requests(id).is_subset(&before.deletion_requests(id)) => Ok(saved),
            Some(_) => self.refresh(&saved).await,
        }
    }

    async fn adopt(&self, archive: Archive, failure: Option<ProviderError>) -> Result<Archive, RepositoryError> {
        let Archive { subject, id, .. } = &archive;
        let key = self.key(subject, *id);
        let object = match (self.store.find(&key, None).await, failure) {
            (Ok(Some(object)), _) => object,
            (_, Some(failure)) | (Err(failure), None) => return Err(failure.into()),
            (Ok(None), None) => return Err(RepositoryError::Missing { subject: subject.clone(), id: *id }),
        };
        let stored = Archive::from_object(subject.clone(), *id, object).ok().filter(|stored| stored.same_capture(&archive));
        let stored = stored.ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id: *id })?;
        drop(self.download(&stored, NamedTempFile::new()?).await?);
        match archive.hold {
            Some(Hold::Until(until)) => self.store.retain_until(&key, stored.version.as_deref(), until).await?,
            Some(Hold::Indefinite) | None => (),
        }
        Ok(Archive { hold: stored.hold.max(archive.hold), ..stored })
    }

    pub async fn download(&self, archive: &Archive, file: NamedTempFile) -> Result<NamedTempFile, RepositoryError> {
        let Archive { subject, id, version, bytes, sha256, .. } = archive;
        file.as_file().set_len(0)?;
        self.store.download(&self.key(subject, *id), version.as_deref(), file.reopen()?).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        let (file, contents) = spawn_blocking(move || digest(file.as_file()).map(|contents| (file, contents))).await.map_err(io::Error::from)??;
        match contents {
            (_, found) if found != *sha256 => Err(RepositoryError::Damaged { subject: subject.clone(), id: *id, expected: hex::encode(sha256), found: hex::encode(found) }),
            (length, _) if length != *bytes => Err(RepositoryError::Conflict { subject: subject.clone(), id: *id }),
            _ => Ok(file),
        }
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let journal = self.journal(subject).await?;
        let is_selected = |key: &str, received| self.parse_key(key).is_some_and(|(_, id)| select(id, received) && journal.reservation(Revision::new(id, None)).is_none());
        let failures = self.store.discard_unfinished(&self.archive_prefix(subject), &is_selected, concurrency).await?;
        let failures = failures.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(_, id)| (id, failure))).collect::<Vec<_>>();
        failures.is_empty().ok_or_else(|| RepositoryError::Unfinished { subject: subject.clone(), failures })
    }

    // --- [JOURNAL]

    pub(crate) async fn journal(&self, subject: &Subject) -> Result<Journal, ProviderError> {
        let prefix = self.journal_prefix(subject);
        let entries = self.store.list(&prefix).await?;
        let archives = self.store.list(&self.archive_prefix(subject)).await?;
        let entries = entries.iter().filter_map(|(key, _)| Entry::parse(key.strip_prefix(&prefix)?)).collect();
        let archives = archives.into_iter().filter_map(|(key, received)| self.parse_key(&key).map(|(_, id)| (id, received))).collect();
        Ok(Journal::new(subject.clone(), archives, entries))
    }

    pub(crate) async fn announce(&self, subject: &Subject, entry: Entry) -> Result<Journal, RepositoryError> {
        const LAGGING: &str = "a listing without an object it had already stored";
        self.write(subject, entry).await?;
        let journal = self.journal(subject).await?;
        let lagging = || ProviderError::Unusable { provider: self.store.provider(), defect: LAGGING, resource: self.entry_key(subject, entry) };
        journal.contains(entry).ok_or_else(lagging)?;
        journal.admit(entry).map(|()| journal)
    }

    fn entry_key(&self, subject: &Subject, entry: Entry) -> String { format!("{}{entry}", self.journal_prefix(subject)) }

    pub(crate) async fn write(&self, subject: &Subject, entry: Entry) -> Result<(), ProviderError> { self.store.create_empty(&self.entry_key(subject, entry)).await }

    pub(crate) async fn erase(&self, subject: &Subject, entries: &[Entry]) -> Result<(), ProviderError> {
        stream::iter(entries).then(async |&entry| self.store.remove(&self.entry_key(subject, entry), None).await).try_collect().await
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
