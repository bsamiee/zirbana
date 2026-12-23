use std::collections::BTreeMap;
use std::fs::FileType;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use itertools::Itertools;
use jiff::Timestamp;
use tokio::{sync, task};

use crate::replacement;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    InUse,
    Orphaned,
    Aging,
}

#[derive(Debug)]
pub struct Cache {
    folder: PathBuf,
    writers: Mutex<BTreeMap<String, Weak<sync::Mutex<()>>>>,
}

impl Cache {
    #[must_use]
    pub fn new(folder: PathBuf) -> Self { Self { folder, writers: Mutex::default() } }

    pub async fn get_or_insert<E: From<io::Error>>(&self, key: &str, produce: impl AsyncFnOnce() -> Result<Vec<u8>, E>) -> Result<Vec<u8>, E> {
        let stored = self.folder.join(key);
        let writing = self.writer(key).lock_owned().await;
        match fs_err::tokio::read(&stored).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => {
                let produced = produce().await?;
                let written = task::spawn_blocking(move || {
                    let _writing = writing;
                    replacement::replace(&stored, 0o644, produced.as_slice()).map(|()| produced)
                });
                Ok(written.await.map_err(io::Error::from)??)
            }
            read => Ok(read?),
        }
    }

    pub async fn prune(&self, oldest: Timestamp) -> io::Result<usize> {
        let (removed, failed) = prune(self.folder.clone(), oldest, |_, kind| Ok::<_, io::Error>(kind.is_file().then_some(Entry::Aging))).await?;
        failed.into_iter().next().map_or(Ok(removed), Err)
    }

    fn writer(&self, key: &str) -> Arc<sync::Mutex<()>> {
        let mut writers = self.writers.lock().unwrap_or_else(PoisonError::into_inner);
        writers.retain(|_, writer| writer.strong_count() != 0);
        let slot = writers.entry(key.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let writer = Arc::new(sync::Mutex::new(()));
            *slot = Arc::downgrade(&writer);
            writer
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn prune<E>(folder: PathBuf, oldest: Timestamp, classify: impl Fn(&Path, FileType) -> Result<Option<Entry>, E> + Send + 'static) -> io::Result<(usize, Vec<E>)>
where E: From<io::Error> + Send + 'static {
    task::spawn_blocking(move || {
        let listed = match fs_err::read_dir(&folder) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok((0, Vec::new())),
            listed => listed?.collect::<io::Result<Vec<_>>>()?,
        };
        let remove = |path: &Path, kind: FileType, orphaned: bool| -> io::Result<bool> {
            let expired = orphaned || Timestamp::try_from(fs_err::symlink_metadata(path)?.modified()?).map_err(io::Error::other)? < oldest;
            match (expired, kind.is_dir()) {
                (false, _) => Ok(false),
                (true, true) => fs_err::remove_dir_all(path).map(|()| true),
                (true, false) => fs_err::remove_file(path).map(|()| true),
            }
        };
        let judge = |entry: &fs_err::DirEntry| -> Result<bool, E> {
            let (path, kind) = (entry.path(), entry.file_type()?);
            let outcome = match classify(&path, kind)? {
                None | Some(Entry::InUse) => Ok(false),
                Some(Entry::Orphaned) => remove(&path, kind, true),
                Some(Entry::Aging) => remove(&path, kind, false),
            };
            match outcome {
                Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
                removed => Ok(removed?),
            }
        };
        let (removed, failed): (Vec<_>, Vec<_>) = listed.iter().map(judge).partition_result();
        Ok((removed.into_iter().filter(|&gone| gone).count(), failed))
    })
    .await
    .map_err(io::Error::from)?
}
