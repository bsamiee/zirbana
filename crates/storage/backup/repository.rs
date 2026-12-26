use core::{cmp::Reverse, future::ready, num::NonZero, time::Duration};
use std::io::{self, Seek};
use std::sync::Arc;
use std::{error::Report, fs::File};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal, http::parse};
use zirbana_object_storage::transfers::Uploaded;

use crate::archives::{Archive, ArchiveFormat, Capture, Defect, Subject, Unread};
use crate::stores::{ArchiveUpload, Hold, Store};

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
    #[error(
        "{}",
        .left.iter().format_with("; ", |(subject, id, source), entry| entry(&format_args!("cannot remove the archive or upload for `{subject}` ({id}): {}", Report::new(source)))))]
    Unremoved { removed: Vec<Archive>, left: Vec<(Subject, Uuid, ProviderError)>, unread: Vec<Unread> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}

#[derive(Debug, Clone)]
pub struct Repository {
    store: Arc<dyn Store>,
    prefix: String,
    format: ArchiveFormat,
}

impl Repository {
    #[must_use]
    pub const fn new(store: Arc<dyn Store>, prefix: String, format: ArchiveFormat) -> Self { Self { store, prefix, format } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{}{id}", self.prefix, subject.object_prefix()) }

    fn parse_key(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    // --- [DISCOVERY]

    pub async fn list(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        self.describe(self.listed(subject).await?, concurrency).await
    }

    async fn describe(&self, listed: impl IntoIterator<Item = (Subject, Uuid, Timestamp)>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let reading = stream::iter(listed).map(async |(subject, id, _)| match self.find(&subject, id).await {
            Err(RepositoryError::Unread(unread)) => Ok(Some(Err(*unread))),
            found => found.map(|found| found.map(Ok)),
        });
        let found = reading.buffered(concurrency.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await?;
        let (mut archives, unread): (Vec<_>, _) = found.into_iter().partition_result();
        archives.sort_by_key(|archive| Reverse(archive.capture_order()));
        Ok((archives, unread))
    }

    pub async fn latest(&self, subject: &Subject) -> Result<Option<Archive>, RepositoryError> {
        let mut listed = self.listed(Some(subject)).await?;
        listed.sort_unstable_by_key(|(.., saved)| Reverse(*saved));
        stream::iter(listed)
            .map(Ok::<_, RepositoryError>)
            .try_fold(None::<Archive>, async |newest, (_, id, saved)| match newest {
                Some(newest) if newest.captured.as_second() > saved.as_second() => Ok(Some(newest)),
                newest => Ok(newest.into_iter().chain(self.find(subject, id).await?).max_by_key(Archive::capture_order)),
            })
            .await
    }

    async fn listed(&self, subject: Option<&Subject>) -> Result<Vec<(Subject, Uuid, Timestamp)>, RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.map_or_default(Subject::object_prefix));
        Ok(self.store.list(&prefix).await?.into_iter().filter_map(|(key, saved)| self.parse_key(&key).map(|(owner, id)| (owner, id, saved))).collect())
    }

    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        match self.store.find(&self.key(subject, id)).await {
            Err(refusal) if refusal.status().is_some_and(|status| matches!(status.as_u16(), 400..=407 | 409..=428 | 430..=499)) || matches!(refusal, ProviderError::Unusable { .. }) =>
                Err(RepositoryError::Unread(Box::new(Unread { subject: subject.clone(), id, defect: Defect::Undescribed { refusal: Arc::new(refusal) } }))),
            found => found?.map(|object| self.format.decode_metadata(subject, id, object)).transpose(),
        }
    }

    // --- [TRANSFER]

    pub async fn save<Description>(&self, Capture { subject, id, captured, is_scheduled, description, file, retain_until }: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let description_error = |source| RepositoryError::Description { subject: subject.clone(), id, source };
        let json = serde_path_to_error::serialize(description, serde_json::value::Serializer).map_err(description_error)?.to_string();
        let decoded_description = parse(json.as_bytes()).map_err(description_error)?;
        let archived = fs_err::tokio::File::open(file).await?;
        let bytes = archived.metadata().await?.len();
        let sha256 = digest(archived.into_parts().0.into_std().await).await?;
        let hold = retain_until.map(Hold::Until);
        let archive = Archive { subject: subject.clone(), id, captured, is_scheduled, version: None, bytes, sha256, hold, description: decoded_description };
        let (key, metadata) = (self.key(subject, id), self.format.encode_metadata(&archive, &json));
        match self.store.create(&key, ArchiveUpload { file, content_type: self.format.content_type, metadata: &metadata, retain_until }).await {
            Ok(Uploaded::Stored { version }) => Ok(Archive { version, ..archive }),
            undecided => match (self.store.find(&key).await, undecided) {
                (Ok(Some(object)), _) => {
                    let stored = self
                        .format
                        .decode_metadata(subject, id, object)
                        .ok()
                        .filter(|stored| *stored == Archive { version: stored.version.clone(), hold: stored.hold, ..archive })
                        .ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })?;
                    let extension = retain_until.filter(|_| stored.hold < hold);
                    OptionFuture::from(extension.map(|until| self.store.retain_until(&key, stored.version.as_deref(), until))).await.transpose()?;
                    Ok(Archive { hold: stored.hold.max(hold), ..stored })
                }
                (_, Err(refused)) => Err(refused.into()),
                (Err(unread), Ok(_)) => Err(unread.into()),
                (Ok(None), Ok(_)) => Err(RepositoryError::Missing { subject: subject.clone(), id }),
            },
        }
    }

    pub async fn open(&self, archive: &Archive, file: File) -> Result<(), RepositoryError> {
        let Archive { subject, id, bytes, sha256, .. } = archive;
        let written = file.try_clone()?;
        self.store.download(&self.key(subject, *id), *bytes, file).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        let found = digest(written).await?;
        (found == *sha256).ok_or_else(|| RepositoryError::Damaged { subject: subject.clone(), id: *id, expected: sha256.clone(), found })
    }

    // --- [RETENTION]

    pub async fn remove(&self, subject: &Subject, id: Uuid, version: Option<&str>) -> Result<(), ProviderError> { self.store.remove(&self.key(subject, id), version).await }

    pub async fn retain(&self, saved: &Archive, keep: Duration, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let listed = self.listed(Some(&saved.subject)).await?;
        let received = listed.iter().find_map(|(_, id, received)| (*id == saved.id).then_some(*received)).ok_or_else(|| RepositoryError::Missing { subject: saved.subject.clone(), id: saved.id })?;
        let cutoff = received.min(saved.captured);
        let (archives, unread) = self.describe(listed.into_iter().filter(|(_, id, _)| *id != saved.id), concurrency).await?;
        let now = Timestamp::now();
        let is_expired = |archive: &Archive| {
            let age = Duration::try_from(cutoff.duration_since(archive.captured));
            archive.is_scheduled && age.is_ok_and(|age| age > keep) && !archive.hold.is_some_and(|hold| hold.is_active(now))
        };
        let removals = stream::iter(archives.into_iter().filter(is_expired)).map(async |archive| match self.remove(&archive.subject, archive.id, archive.version.as_deref()).await {
            Ok(()) => Some(Ok(archive)),
            Err(source) if matches!(source.refusal(), Some(Refusal::State(_))) => None,
            Err(source) => Some(Err((archive.subject, archive.id, source))),
        });
        let (removed, left): (_, Vec<_>) = removals.buffered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await.into_iter().partition_result();
        match left.as_slice() {
            [] => Ok((removed, unread)),
            _ => Err(RepositoryError::Unremoved { removed, left, unread }),
        }
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let is_selected = |key: &str, received| self.parse_key(key).is_some_and(|(_, id)| select(id, received));
        let failed = self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.object_prefix()), &is_selected, concurrency).await?;
        let left = failed.into_iter().filter_map(|(key, failure)| self.parse_key(&key).map(|(owner, id)| (owner, id, failure))).collect::<Vec<_>>();
        left.is_empty().ok_or_else(|| RepositoryError::Unremoved { removed: Vec::new(), left, unread: Vec::new() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn digest(mut file: File) -> io::Result<String> {
    spawn_blocking(move || {
        file.rewind()?;
        zirbana_filesystem::digest(file).map(hex::encode)
    })
    .await?
}
