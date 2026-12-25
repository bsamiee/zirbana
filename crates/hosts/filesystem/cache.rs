use core::mem::DropGuard;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};

use fs_err::os::unix::fs::symlink;
use itertools::Itertools;
use sha2::{Digest, Sha256};

use crate::locks::{Access, Lock};
use crate::{blocking, existing, replacement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Cache {
    folder: PathBuf,
    owner: PathBuf,
}

impl Cache {
    #[must_use]
    pub const fn new(folder: PathBuf, owner: PathBuf) -> Self { Self { folder, owner } }

    pub async fn get_or_insert<E: From<io::Error>>(&self, key: &str, purpose: &str, produce: impl AsyncFnOnce() -> Result<Vec<u8>, E>) -> Result<Vec<u8>, E> {
        let (key, purpose) = (name(key), name(purpose));
        if let Some(held) = self.read(&key, &purpose).await? {
            return Ok(held);
        }
        let lock = locks(&self.folder).join(&key);
        let producing = DropGuard::new(Lock::acquire_async(&lock, Access::Exclusive).await?, move |_held| drop(fs_err::remove_file(lock)));
        if let Some(held) = self.read(&key, &purpose).await? {
            return Ok(held);
        }
        let produced = produce().await?;
        let cache = self.clone();
        let storing = blocking(move || {
            let _producing = producing;
            let _open = open(&cache.folder, Access::Shared)?;
            replacement::replace(&cache.folder.join(&key), 0o644, produced.as_slice())?;
            cache.keep(&key, &purpose).map(|()| produced)
        });
        Ok(storing.await?)
    }

    async fn read(&self, key: &str, purpose: &str) -> io::Result<Option<Vec<u8>>> {
        let (cache, key, purpose) = (self.clone(), key.to_owned(), purpose.to_owned());
        let reading = blocking(move || {
            let _open = open(&cache.folder, Access::Shared)?;
            let held = existing(fs_err::read(cache.folder.join(&key)))?;
            held.map(|held| cache.keep(&key, &purpose).map(|()| held)).transpose()
        });
        reading.await
    }

    fn keep(&self, key: &str, purpose: &str) -> io::Result<()> {
        let owner = path::absolute(&self.owner)?;
        let needing = self.needing(&owner);
        let kept = needing.with_added_extension(purpose);
        fs_err::create_dir_all(links(&self.folder))?;
        present(symlink(owner, needing))?;
        existing(fs_err::remove_file(&kept))?;
        present(fs_err::hard_link(self.folder.join(key), kept))
    }

    fn needing(&self, owner: &Path) -> PathBuf { links(&self.folder).join(name(owner.as_os_str().as_encoded_bytes())) }

    pub async fn retain(&self, purposes: impl IntoIterator<Item: AsRef<str>>) -> io::Result<()> {
        let (cache, stated) = (self.clone(), purposes.into_iter().map(|purpose| name(purpose.as_ref())).collect::<BTreeSet<_>>());
        let retaining = blocking(move || {
            let _open = open(&cache.folder, Access::Shared)?;
            let needing = cache.needing(&path::absolute(&cache.owner)?);
            let is_left = |link: &Path| link.file_stem() == needing.file_name() && link.extension().and_then(OsStr::to_str).is_some_and(|purpose| !stated.contains(purpose));
            sweep(&links(&cache.folder), |link| Ok(is_left(link).then_some(()))).map(drop)
        });
        retaining.await
    }

    pub async fn prune(folder: PathBuf) -> io::Result<usize> {
        let pruning = blocking(move || {
            let _open = open(&folder, Access::Exclusive)?;
            sweep(&links(&folder), |link| existing(fs_err::metadata(link.with_extension(""))).map(|owner| owner.is_none().then_some(())))?;
            sweep(&locks(&folder), |lock| Lock::try_acquire(lock, Access::Exclusive))?;
            sweep(&folder, |stored| fs_err::symlink_metadata(stored).map(|held| (held.is_file() && held.nlink() == 1).then_some(())))
        });
        pruning.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn name(stated: impl AsRef<[u8]>) -> String { hex::encode(Sha256::digest(stated)) }

fn links(folder: &Path) -> PathBuf { folder.with_added_extension("links") }

fn locks(folder: &Path) -> PathBuf { folder.with_added_extension("locks") }

fn open(folder: &Path, access: Access) -> io::Result<Lock> { Lock::acquire(&folder.with_added_extension("lock"), access) }

fn present(made: io::Result<()>) -> io::Result<()> {
    match made {
        Err(present) if present.kind() == ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

fn sweep<T>(folder: &Path, unneeded: impl Fn(&Path) -> io::Result<Option<T>>) -> io::Result<usize> {
    let listed = existing(fs_err::read_dir(folder))?.into_iter().flatten().collect::<io::Result<Vec<_>>>()?;
    let remove = |entry: &fs_err::DirEntry| {
        let removing = unneeded(&entry.path())?.map(|_held| existing(fs_err::remove_file(entry.path())));
        Ok(removing.transpose()?.flatten().is_some())
    };
    let (removed, failed): (Vec<_>, Vec<io::Error>) = listed.iter().map(remove).partition_result();
    failed.into_iter().next().map_or(Ok(removed.into_iter().filter(|&gone| gone).count()), Err)
}
