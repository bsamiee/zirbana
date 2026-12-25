use core::cmp::Reverse;
use core::num::NonZero;
use std::fs::File;
use std::io::{self, Seek};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_object_storage::transfers::Uploaded;

use crate::archives::{Archive, ArchiveFormat, Capture, Subject, Unread, encode};
use crate::errors::RepositoryError;
use crate::stores::{Contents, Hold, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Repository {
    store: Arc<dyn Store>,
    prefix: String,
    format: ArchiveFormat,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    #[must_use]
    pub const fn new(store: Arc<dyn Store>, prefix: String, format: ArchiveFormat) -> Self { Self { store, prefix, format } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{}{id}", self.prefix, subject.path()) }

    fn source(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }

    // --- [ARCHIVES]

    pub async fn list(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<(Vec<Archive>, Vec<Unread>), RepositoryError> {
        let read = async |(source, id, _): (Subject, Uuid, _)| Ok::<_, ProviderError>(self.store.find(&self.key(&source, id)).await?.map(|object| self.format.read(&source, id, object)));
        let found = stream::iter(self.listed(subject).await?).map(read).buffered(concurrency.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await?;
        let (mut archives, unread): (Vec<_>, _) = found.into_iter().partition_result();
        archives.sort_by_key(|archive| Reverse(archive.order()));
        Ok((archives, unread))
    }

    pub async fn latest(&self, subject: &Subject) -> Result<Option<Archive>, RepositoryError> {
        let mut listed = self.listed(Some(subject)).await?;
        listed.sort_unstable_by_key(|(.., saved)| Reverse(*saved));
        let newest = stream::iter(listed).map(Ok::<_, RepositoryError>).try_fold(None::<Archive>, async |newest, (_, id, saved)| match newest {
            Some(newest) if newest.captured.as_second() > saved.as_second() => Ok(Some(newest)),
            newest => Ok(newest.into_iter().chain(self.find(subject, id).await?).max_by_key(Archive::order)),
        });
        newest.await
    }

    async fn listed(&self, subject: Option<&Subject>) -> Result<Vec<(Subject, Uuid, Timestamp)>, RepositoryError> {
        let listed = self.store.list(&format!("{}{}", self.prefix, subject.map_or_default(Subject::path))).await?;
        Ok(listed.into_iter().filter_map(|(key, saved)| self.source(&key).map(|(source, id)| (source, id, saved))).collect())
    }

    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        Ok(self.store.find(&self.key(subject, id)).await?.map(|object| self.format.read(subject, id, object)).transpose()?)
    }

    pub async fn save<Description>(&self, Capture { subject, id, captured, description, file, retain_until }: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let (text, stated) = encode(description).map_err(|source| RepositoryError::Description { subject: subject.clone(), id, source })?;
        let archived = fs_err::tokio::File::open(file).await?;
        let bytes = archived.metadata().await?.len();
        let sha256 = digest(archived.into_parts().0.into_std().await).await?;
        let sent = Archive { subject: subject.clone(), id, captured, version: None, bytes, sha256, hold: retain_until.map(Hold::Until), description: stated };
        let (key, fields) = (self.key(subject, id), self.format.fields(&sent, text));
        match self.store.create(&key, Contents { file, content_type: self.format.content_type, metadata: &fields, retain_until }).await {
            Ok(Uploaded::Stored { version }) => Ok(Archive { version, ..sent }),
            undecided => match (self.store.find(&key).await, undecided) {
                (Ok(Some(object)), _) => {
                    let held = self.format.read(subject, id, object).ok().filter(|held| *held == Archive { version: held.version.clone(), hold: held.hold, ..sent.clone() });
                    let held = held.ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })?;
                    let extended = retain_until.filter(|_| held.hold < sent.hold);
                    OptionFuture::from(extended.map(|until| self.store.retain_until(&key, held.version.as_deref(), until))).await.transpose()?;
                    Ok(Archive { hold: held.hold.max(sent.hold), ..held })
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

    // --- [REMOVAL]

    pub async fn remove(&self, archives: &[Archive], concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let (removed, left) = self.removals(archives.to_vec(), concurrency).await;
        unless_left(removed, left, Vec::new())
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let (archives, unread) = self.list(Some(subject), concurrency).await?;
        let ended = Some(Hold::Until(Timestamp::now()));
        let expired = archives.into_iter().skip(keep.get()).filter(|archive| archive.hold <= ended).collect();
        let (removed, left) = self.removals(expired, concurrency).await;
        unless_left(removed, left.into_iter().filter(|(.., source)| !matches!(source.refusal(), Some(Refusal::State(_)))).collect(), unread)
    }

    async fn removals(&self, archives: Vec<Archive>, concurrency: NonZero<usize>) -> (Vec<Archive>, Vec<(Subject, Uuid, ProviderError)>) {
        let removals = stream::iter(archives).map(async |archive| {
            let answer = self.store.remove(&self.key(&archive.subject, archive.id), archive.version.as_deref()).await;
            match answer {
                Ok(()) => Ok(archive),
                Err(source) => Err((archive.subject, archive.id, source)),
            }
        });
        removals.buffered(concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result()
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let is_selected = |key: &str, received| self.source(key).is_some_and(|(_, id)| select(id, received));
        let failed = self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.path()), &is_selected, concurrency).await?;
        let left = failed.into_iter().filter_map(|(key, failure)| self.source(&key).map(|(source, id)| (source, id, failure)));
        unless_left(Vec::new(), left.collect(), Vec::new()).map(drop)
    }
}

fn unless_left(removed: Vec<Archive>, left: Vec<(Subject, Uuid, ProviderError)>, unread: Vec<Unread>) -> Result<Vec<Archive>, RepositoryError> {
    if left.is_empty() && unread.is_empty() { Ok(removed) } else { Err(RepositoryError::Unremoved { removed, left, unread }) }
}

async fn digest(mut file: File) -> io::Result<String> {
    let hashed = spawn_blocking(move || {
        file.rewind()?;
        zirbana_filesystem::digest(file).map(hex::encode)
    });
    hashed.await?
}
