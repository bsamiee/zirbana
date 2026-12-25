use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::FileType;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};

use fs_err::os::unix::fs::symlink;
use hmac_sha256::Hash;
use itertools::Itertools;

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
        let producing = Lock::acquire_async(&lock, Access::Exclusive).await?;
        if let Some(held) = self.read(&key, &purpose).await? {
            return Ok(held);
        }
        let produced = produce().await?;
        let cache = self.clone();
        let storing = blocking(move || {
            let _producing = producing;
            let _open = open(&cache.folder, Access::Shared)?;
            replacement::replace(&cache.folder.join(&key), 0o644, produced.as_slice())?;
            cache.keep(&key, &purpose)?;
            existing(fs_err::remove_file(&lock)).map(|_| produced)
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
            let _open = open(&cache.folder, Access::Exclusive)?;
            let needing = cache.needing(&path::absolute(&cache.owner)?);
            let is_left = |link: &Path| link.file_stem() == needing.file_name() && link.extension().and_then(OsStr::to_str).is_some_and(|purpose| !stated.contains(purpose));
            let (_, failed) = sweep(&links(&cache.folder), |link, _| Ok::<_, io::Error>(is_left(link)))?;
            failed.into_iter().next().map_or(Ok(()), Err)
        });
        retaining.await
    }

    pub async fn prune(folder: PathBuf) -> io::Result<usize> {
        let pruning = blocking(move || {
            let _open = open(&folder, Access::Exclusive)?;
            let (_, unread) = sweep(&links(&folder), |link, _| existing(fs_err::metadata(link.with_extension(""))).map(|owner| owner.is_none()))?;
            let (_, unlocked) = sweep(&locks(&folder), |lock, _| Lock::is_held(lock).map(|held| !held))?;
            let (removed, failed) = sweep(&folder, |stored, kind| fs_err::symlink_metadata(stored).map(|held| kind.is_file() && held.nlink() == 1))?;
            unread.into_iter().chain(unlocked).chain(failed).next().map_or(Ok(removed), Err)
        });
        pruning.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn name(stated: impl AsRef<[u8]>) -> String { hex::encode(Hash::hash(stated.as_ref())) }

fn links(folder: &Path) -> PathBuf { folder.with_added_extension("links") }

fn locks(folder: &Path) -> PathBuf { folder.with_added_extension("locks") }

fn open(folder: &Path, access: Access) -> io::Result<Lock> { Lock::acquire(&folder.with_added_extension("lock"), access) }

fn present(made: io::Result<()>) -> io::Result<()> {
    match made {
        Err(present) if present.kind() == ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

pub async fn prune<E>(folder: PathBuf, is_unneeded: impl Fn(&Path, FileType) -> Result<bool, E> + Send + 'static) -> io::Result<(usize, Vec<E>)>
where E: From<io::Error> + Send + 'static {
    blocking(move || sweep(&folder, is_unneeded)).await
}

fn sweep<E: From<io::Error>>(folder: &Path, is_unneeded: impl Fn(&Path, FileType) -> Result<bool, E>) -> io::Result<(usize, Vec<E>)> {
    let Some(listed) = existing(fs_err::read_dir(folder))? else { return Ok((0, Vec::new())) };
    let remove = |entry: &fs_err::DirEntry| -> Result<bool, E> {
        let (path, kind) = (entry.path(), entry.file_type()?);
        Ok(is_unneeded(&path, kind)? && existing(if kind.is_dir() { fs_err::remove_dir_all(&path) } else { fs_err::remove_file(&path) })?.is_some())
    };
    let (removed, failed): (Vec<_>, Vec<_>) = listed.collect::<io::Result<Vec<_>>>()?.iter().map(remove).partition_result();
    Ok((removed.into_iter().filter(|&gone| gone).count(), failed))
}
