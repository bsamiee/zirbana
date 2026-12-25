use core::cmp::Reverse;
use core::num::NonZero;
use core::slice;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};
use std::sync::Arc;

use aws_lc_rs::digest::{Context, SHA256};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::Serialize;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_accounts::Refusal;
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

    pub async fn list(&self, subject: Option<&Subject>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let keys = self.store.list(&format!("{}{}", self.prefix, subject.map_or_default(Subject::path))).await?;
        let named = keys.iter().filter_map(|key| self.source(key)).filter(|(source, _)| subject.is_none_or(|subject| subject == source)).collect::<Vec<_>>();
        let found = stream::iter(named).map(async |(source, id)| self.find(&source, id).await).buffer_unordered(concurrency.get());
        let mut archives = found.try_filter_map(async |archive| Ok(archive)).try_collect::<Vec<_>>().await?;
        archives.sort_unstable_by_key(|archive| Reverse((archive.captured, archive.id)));
        Ok(archives)
    }

    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        Ok(self.store.find(&self.key(subject, id)).await?.and_then(|object| self.format.read(subject, id, &object)))
    }

    pub async fn save<Description>(&self, Capture { subject, id, captured, description, file, retain_until }: Capture<'_, Description>) -> Result<Archive, RepositoryError>
    where Description: Serialize + ?Sized {
        let (text, stated) = encode(description).map_err(|source| RepositoryError::Description { subject: subject.clone(), id, source })?;
        let archived = fs_err::tokio::File::open(file).await?;
        let bytes = archived.metadata().await?.len();
        let sha256 = digest(archived.into_parts().0.into_std().await).await?;
        let sent = Archive { subject: subject.clone(), id, captured, bytes, sha256, hold: retain_until.map(Hold::Until), description: stated };
        let (key, fields) = (self.key(subject, id), self.format.fields(&sent, text));
        match self.store.create(&key, Contents { file, content_type: self.format.content_type, metadata: &fields, retain_until }).await {
            Ok(Uploaded::Stored { .. }) => Ok(sent),
            undecided => match (self.store.find(&key).await, undecided) {
                (Ok(Some(object)), _) => {
                    let held = self.format.read(subject, id, &object).filter(|held| *held == Archive { hold: held.hold, ..sent.clone() });
                    let held = held.ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })?;
                    let extended = retain_until.filter(|_| held.hold < sent.hold);
                    OptionFuture::from(extended.map(|until| self.store.retain_until(&object, until))).await.transpose()?;
                    Ok(Archive { hold: held.hold.max(sent.hold), ..held })
                }
                (_, Err(refused)) => Err(refused.into()),
                (Err(unread), Ok(_)) => Err(unread.into()),
                (Ok(None), Ok(_)) => Err(RepositoryError::Missing { subject: subject.clone(), id }),
            },
        }
    }

    pub async fn open(&self, archive: &Archive, file: File) -> Result<(), RepositoryError> {
        let Archive { subject, id, sha256, .. } = archive;
        let written = file.try_clone()?;
        self.store.download(&self.key(subject, *id), file).await?.ok_or_else(|| RepositoryError::Missing { subject: subject.clone(), id: *id })?;
        let found = digest(written).await?;
        (found == *sha256).ok_or_else(|| RepositoryError::Damaged { subject: subject.clone(), id: *id, expected: sha256.clone(), found })
    }

    // --- [REMOVAL]

    pub async fn remove(&self, archives: &[Archive], concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let keys = archives.iter().map(|archive| self.key(&archive.subject, archive.id)).collect::<Vec<_>>();
        let found = stream::iter(keys).map(async |key| self.store.find(&key).await).buffer_unordered(concurrency.get());
        let objects = found.try_filter_map(async |object| Ok(object)).try_collect::<Vec<_>>().await?;
        Ok(self.store.remove(&objects, concurrency).await?)
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<Vec<Archive>, RepositoryError> {
        let archives = self.list(Some(subject), concurrency).await?;
        let ended = Some(Hold::Until(Timestamp::now()));
        let expired = archives.into_iter().skip(keep.get()).filter(|archive| archive.hold <= ended).collect::<Vec<_>>();
        let removals = stream::iter(expired).map(async |archive| match self.remove(slice::from_ref(&archive), NonZero::<usize>::MIN).await {
            Err(RepositoryError::Storage(refused)) if matches!(refused.refusal(), Some(Refusal::State(_))) => Ok(None),
            removed => removed.map(|()| Some(archive)),
        });
        removals.buffered(concurrency.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::transpose).collect()
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync) -> Result<(), RepositoryError> {
        let is_selected = |key: &str, received| self.source(key).is_some_and(|(source, id)| source == *subject && select(id, received));
        Ok(self.store.discard_unfinished(&format!("{}{}", self.prefix, subject.path()), &is_selected).await?)
    }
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
