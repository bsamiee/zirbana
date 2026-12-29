use core::mem::DropGuard;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};
use std::{collections::BTreeSet, ffi::OsStr};

use fs_err::os::unix::fs::symlink;
use itertools::Itertools;
use sha2::{Digest, Sha256};

use crate::locks::{Access, Condition, Lock};
use crate::{blocking, existing, replace};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Cache {
    folder: PathBuf,
    owner: PathBuf,
}

impl Cache {
    #[must_use]
    pub const fn new(folder: PathBuf, owner: PathBuf) -> Self { Self { folder, owner } }

    fn owner_link(&self, owner: &Path) -> PathBuf { links(&self.folder).join(hash_name(owner.as_os_str().as_encoded_bytes())) }

    pub async fn get_or_insert<E: From<io::Error>>(&self, key: &str, purpose: &str, produce: impl AsyncFnOnce() -> Result<Vec<u8>, E>) -> Result<Vec<u8>, E> {
        let (key, purpose) = (hash_name(key), hash_name(purpose));
        let entry = self.folder.join(&key);
        let read = || {
            let (cache, entry, purpose) = (self.clone(), entry.clone(), purpose.clone());
            blocking(move || {
                let _lock = lock_cache(&cache.folder, Access::Shared)?;
                existing(fs_err::read(&entry))?.map(|bytes| cache.link(&entry, &purpose).map(|()| bytes)).transpose()
            })
        };
        if let Some(bytes) = read().await? {
            return Ok(bytes);
        }
        let path = locks(&self.folder).join(key);
        let producer = DropGuard::new(Lock::acquire_async(&path, Access::Exclusive).await?, move |_lock| drop(fs_err::remove_file(path)));
        if let Some(bytes) = read().await? {
            return Ok(bytes);
        }
        let (bytes, cache) = (produce().await?, self.clone());
        blocking(move || {
            let _producer = producer;
            let _lock = lock_cache(&cache.folder, Access::Shared)?;
            replace(&entry, Some(0o644), bytes.as_slice())?;
            cache.link(&entry, &purpose).map(|()| bytes)
        })
        .await
        .map_err(E::from)
    }

    fn link(&self, entry: &Path, purpose: &str) -> io::Result<()> {
        let owner = path::absolute(&self.owner)?;
        let owner_link = self.owner_link(&owner);
        let purpose_link = owner_link.with_added_extension(purpose);
        let folder = links(&self.folder);
        fs_err::create_dir_all(&folder)?;
        allow_existing(symlink(owner, owner_link))?;
        let staged = tempfile::Builder::new().suffix(".pending").make_in(folder, |path| fs_err::hard_link(entry, path))?;
        fs_err::rename(staged.path(), purpose_link)
    }

    pub async fn retain(&self, purposes: impl IntoIterator<Item: AsRef<str>>) -> io::Result<()> {
        let cache = self.clone();
        let retained = purposes.into_iter().map(|purpose| hash_name(purpose.as_ref())).collect::<BTreeSet<_>>();
        blocking(move || {
            let _lock = lock_cache(&cache.folder, Access::Exclusive)?;
            let owner = cache.owner_link(&path::absolute(&cache.owner)?);
            let is_unused = |link: &Path| link.file_stem() == owner.file_name() && link.extension().and_then(OsStr::to_str).is_some_and(|purpose| !retained.contains(purpose));
            remove_entries(&links(&cache.folder), |link| Ok(is_unused(link).then_some(()))).map(drop)
        })
        .await
    }

    pub async fn prune(folder: PathBuf) -> io::Result<usize> {
        blocking(move || {
            let _lock = lock_cache(&folder, Access::Exclusive)?;
            remove_entries(&links(&folder), |link| existing(fs_err::metadata(link.with_extension(""))).map(|owner| owner.is_none().then_some(())))?;
            remove_entries(&locks(&folder), |path| Lock::acquire_if(path, Access::Exclusive, Condition::Free))?;
            remove_entries(&folder, |entry| fs_err::symlink_metadata(entry).map(|metadata| (metadata.is_file() && metadata.nlink() == 1).then_some(())))
        })
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn hash_name(value: impl AsRef<[u8]>) -> String { hex::encode(Sha256::digest(value)) }

fn links(folder: &Path) -> PathBuf { folder.with_added_extension("links") }

fn locks(folder: &Path) -> PathBuf { folder.with_added_extension("locks") }

fn lock_cache(folder: &Path, access: Access) -> io::Result<Lock> { Lock::acquire(&folder.with_added_extension("lock"), access) }

fn allow_existing(result: io::Result<()>) -> io::Result<()> { result.or_else(|error| (error.kind() == ErrorKind::AlreadyExists).ok_or(error)) }

fn remove_entries<T>(folder: &Path, select: impl Fn(&Path) -> io::Result<Option<T>>) -> io::Result<usize> {
    let entries = existing(fs_err::read_dir(folder))?.into_iter().flatten().collect::<io::Result<Vec<_>>>()?;
    let remove = |entry: fs_err::DirEntry| {
        let path = entry.path();
        Ok(select(&path)?.map(|_guard| existing(fs_err::remove_file(path))).transpose()?.flatten().is_some())
    };
    let (removed, errors): (Vec<_>, Vec<io::Error>) = entries.into_iter().map(remove).partition_result();
    errors.into_iter().next().map_or_else(|| Ok(removed.into_iter().filter(|&deleted| deleted).count()), Err)
}
