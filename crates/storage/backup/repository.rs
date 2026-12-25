use core::cmp::Reverse;
use core::num::NonZero;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};
use std::sync::Arc;

use aws_lc_rs::digest::{Context, SHA256};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_object_storage::transfers::Uploaded;

use crate::archives::{Archive, ArchiveFormat, Capture, Subject, encode};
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

    pub async fn list(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> { self.read(self.listed(subject).await?, concurrency).await }

    pub async fn latest(&self, subject: &Subject) -> Result<Option<Archive>, RepositoryError> {
        let mut listed = self.listed(Some(subject)).await?;
        listed.sort_unstable_by_key(|(.., saved)| Reverse(*saved));
        let newest = stream::iter(listed).map(Ok::<_, RepositoryError>).try_fold(None::<Archive>, async |newest, (subject, id, saved)| match newest {
            Some(newest) if newest.captured.as_second() > saved.as_second() => Ok(Some(newest)),
            newest => Ok(newest.into_iter().chain(self.find(&subject, id).await?).max_by_key(Archive::order)),
        });
        newest.await
    }

    async fn listed(&self, subject: Option<&Subject>) -> Result<Vec<(Subject, Uuid, Timestamp)>, RepositoryError> {
        let listed = self.store.list(&format!("{}{}", self.prefix, subject.map_or_default(Subject::path))).await?;
        Ok(listed.into_iter().filter_map(|(key, saved)| self.source(&key).map(|(subject, id)| (subject, id, saved))).collect())
    }

    async fn read(&self, listed: Vec<(Subject, Uuid, Timestamp)>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let found = stream::iter(listed).map(async |(subject, id, _)| self.find(&subject, id).await).buffer_unordered(concurrency.get());
        let mut archives = found.try_filter_map(async |archive| Ok(archive)).try_collect::<Vec<_>>().await?;
        archives.sort_unstable_by_key(|archive| Reverse(archive.order()));
        Ok(archives)
    }

    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        Ok(self.store.find(&self.key(subject, id)).await?.and_then(|object| self.format.read(subject, id, object)))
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
                    let held = self.format.read(subject, id, object).filter(|held| *held == Archive { version: held.version.clone(), hold: held.hold, ..sent.clone() });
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
        let removals = stream::iter(archives.to_vec()).map(async |archive| {
            let answer = self.store.remove(&self.key(&archive.subject, archive.id), archive.version.as_deref()).await;
            match answer {
                Ok(()) => Ok(archive),
                Err(source) => Err((archive.subject, archive.id, source)),
            }
        });
        let (removed, left) = removals.buffered(concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        unless_left(removed, left)
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let listed = Some(self.listed(Some(subject)).await?).filter(|listed| listed.len() > keep.get());
        let archives = self.read(listed.unwrap_or_default(), concurrency).await?;
        let ended = Some(Hold::Until(Timestamp::now()));
        let expired = archives.into_iter().skip(keep.get()).filter(|archive| archive.hold <= ended).collect::<Vec<_>>();
        match self.remove(&expired, concurrency).await {
            Err(RepositoryError::Unremoved { removed, left }) if left.iter().all(|(.., source)| matches!(source.refusal(), Some(Refusal::State(_)))) => Ok(removed),
            outcome => outcome,
        }
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let is_selected = |key: &str, received| self.source(key).is_some_and(|(_, id)| select(id, received));
        let failed = self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.path()), &is_selected, concurrency).await?;
        let left = failed.into_iter().filter_map(|(key, source)| self.source(&key).map(|(subject, id)| (subject, id, source)));
        unless_left(Vec::new(), left.collect()).map(drop)
    }
}

fn unless_left(removed: Vec<Archive>, left: Vec<(Subject, Uuid, ProviderError)>) -> Result<Vec<Archive>, RepositoryError> {
    if left.is_empty() { Ok(removed) } else { Err(RepositoryError::Unremoved { removed, left }) }
}

async fn digest(mut file: File) -> io::Result<String> {
    let hashed = spawn_blocking(move || {
        let mut hash = Context::new(&SHA256);
        file.rewind()?;
        let mut contents = BufReader::with_capacity(1024 * 1024, file);
        while let read @ [_, ..] = contents.fill_buf()? {
            hash.update(read);
            let count = read.len();
            contents.consume(count);
        }
        Ok(hex::encode(hash.finish()))
    });
    hashed.await.map_err(io::Error::other)?
}
