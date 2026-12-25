use std::fs::FileType;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::Timestamp;

use crate::locks::{Access, Lock};
use crate::{blocking, existing, replacement};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Orphaned,
    Aging,
}

#[derive(Debug)]
pub struct Cache {
    folder: PathBuf,
    owner: PathBuf,
}

impl Cache {
    #[must_use]
    pub const fn new(folder: PathBuf, owner: PathBuf) -> Self { Self { folder, owner } }

    pub async fn get_or_insert<E: From<io::Error>>(&self, key: &str, purpose: &str, produce: impl AsyncFnOnce() -> Result<Vec<u8>, E>) -> Result<Vec<u8>, E> {
        if let Some(held) = self.keep(key, purpose).await? {
            return Ok(held);
        }
        let (stored, lock) = (self.folder.join(key), self.folder.with_added_extension("locks").join(key));
        let writing = Lock::acquire_async(&lock, Access::Exclusive).await?;
        if let Some(held) = self.keep(key, purpose).await? {
            return Ok(held);
        }
        let produced = produce().await?;
        let replacing = blocking(move || {
            let _writing = writing;
            replacement::replace(&stored, 0o644, produced.as_slice())?;
            existing(fs_err::remove_file(&lock)).map(|_| produced)
        });
        let written = replacing.await?;
        Ok(self.keep(key, purpose).await?.unwrap_or(written))
    }

    async fn keep(&self, key: &str, purpose: &str) -> io::Result<Option<Vec<u8>>> {
        let kept = owners(&self.folder).join(hex::encode(Hash::hash(self.owner.as_os_str().as_encoded_bytes())));
        let (stored, purpose, owner) = (self.folder.join(key), kept.join(purpose), self.owner.clone());
        let keeping = blocking(move || {
            let Some(held) = existing(fs_err::read(&stored))? else { return Ok(None) };
            let _keeping = Lock::acquire(&kept.join("lock"), Access::Exclusive)?;
            match fs_err::os::unix::fs::symlink(&owner, kept.join(OWNER)) {
                Err(present) if present.kind() == ErrorKind::AlreadyExists => Ok(()),
                linked => linked,
            }?;
            existing(fs_err::remove_file(&purpose))?;
            existing(fs_err::hard_link(&stored, &purpose)).map(|_| Some(held))
        });
        keeping.await
    }

    pub async fn prune(folder: PathBuf) -> io::Result<usize> {
        let is_abandoned = |kept: &Path, kind: FileType| Ok::<_, io::Error>((kind.is_dir() && !fs_err::exists(kept.join(OWNER))?).then_some(Entry::Orphaned));
        let is_unneeded = |stored: &Path, kind: FileType| Ok::<_, io::Error>((kind.is_file() && fs_err::symlink_metadata(stored)?.nlink() == 1).then_some(Entry::Orphaned));
        let (_, left) = prune(owners(&folder), Timestamp::MIN, is_abandoned).await?;
        let (removed, failed) = prune(folder, Timestamp::MIN, is_unneeded).await?;
        left.into_iter().chain(failed).next().map_or(Ok(removed), Err)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn owners(folder: &Path) -> PathBuf { folder.with_added_extension("owners") }

pub async fn prune<E>(folder: PathBuf, oldest: Timestamp, classify: impl Fn(&Path, FileType) -> Result<Option<Entry>, E> + Send + 'static) -> io::Result<(usize, Vec<E>)>
where E: From<io::Error> + Send + 'static {
    blocking(move || {
        let Some(listed) = existing(fs_err::read_dir(&folder))? else { return Ok((0, Vec::new())) };
        let remove = |entry: &fs_err::DirEntry| -> Result<bool, E> {
            let (path, kind) = (entry.path(), entry.file_type()?);
            let expired = match classify(&path, kind)? {
                None => false,
                Some(Entry::Orphaned) => true,
                Some(Entry::Aging) => match existing(fs_err::symlink_metadata(&path))? {
                    Some(held) => Timestamp::try_from(held.modified()?).map_err(io::Error::other)? < oldest,
                    None => false,
                },
            };
            Ok(expired && existing(if kind.is_dir() { fs_err::remove_dir_all(&path) } else { fs_err::remove_file(&path) })?.is_some())
        };
        let (removed, failed): (Vec<_>, Vec<_>) = listed.collect::<io::Result<Vec<_>>>()?.iter().map(remove).partition_result();
        Ok((removed.into_iter().filter(|&gone| gone).count(), failed))
    })
    .await
}
