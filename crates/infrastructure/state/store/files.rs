use core::any::Any;
use std::io::{self, ErrorKind, Read};
use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::Timestamp;
use object_store::{Error, Result, UpdateVersion, path::Path};
use sha2::{Digest, Sha256};
use tokio::task;
use walkdir::WalkDir;
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};

use super::{Store, Stored, failed};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK_FILE: &str = "~lock";

const STAGED: &str = ".tmp";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{}", root.display())]
pub struct Files {
    root: Arc<std::path::Path>,
}

impl Files {
    #[must_use]
    pub fn new(root: PathBuf) -> Self { Self { root: root.into() } }

    async fn with_file<T: Send + 'static>(&self, key: &Path, work: impl FnOnce(&std::path::Path, PathBuf) -> io::Result<T> + Send + 'static) -> Result<T> {
        let (root, file) = (Arc::clone(&self.root), self.root.join(key.as_ref()));
        task::spawn_blocking(move || work(&root, file)).await?.map_err(|source| match source.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Error::PermissionDenied { path: key.to_string(), source: source.into() },
            ErrorKind::Unsupported => Error::NotImplemented { operation: source.to_string(), implementer: self.to_string() },
            _ => failed("file", source),
        })
    }

    async fn with_locked_file<T: Send + 'static>(&self, key: &Path, work: impl FnOnce(&std::path::Path, PathBuf) -> io::Result<T> + Send + 'static) -> Result<T> {
        self.with_file(key, move |root, file| {
            let _lock = Lock::acquire(&root.join(LOCK_FILE), Access::Exclusive)?;
            work(root, file)
        })
        .await
    }
}

#[async_trait]
impl Store for Files {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.with_file(key, |_, file| read_record(&file)).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let at = at.cloned();
        self.with_locked_file(key, move |_, file| {
            let unchanged = read_record(&file)?.map(|found| found.version) == at;
            unchanged.then(|| zirbana_filesystem::replace(&file, Some(0o600), bytes.as_ref()).map(|()| content_version(&bytes))).transpose()
        })
        .await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        self.with_file(prefix, |root, folder| {
            let entries = WalkDir::new(folder).min_depth(1).into_iter().filter(|entry| !matches!(entry, Err(absent) if absent.io_error().is_some_and(|source| source.kind() == ErrorKind::NotFound)));
            let files = entries.filter(|entry| !entry.as_ref().is_ok_and(|entry| entry.file_type().is_dir()));
            let keys = files.filter_map(|entry| entry.map(|file| Path::parse(file.path().strip_prefix(root).ok()?.to_str()?).ok()).transpose());
            let is_internal = |key: &Path| key.filename().is_some_and(|name| name == LOCK_FILE || name.starts_with(STAGED));
            Ok(keys.filter(|key| !key.as_ref().is_ok_and(is_internal)).collect::<Result<_, walkdir::Error>>()?)
        })
        .await
    }

    async fn remove(&self, key: &Path) -> Result<()> {
        self.with_locked_file(key, |root, file| {
            existing(fs_err::remove_file(&file))?;
            file.ancestors().skip(1).take_while(|folder| *folder != root).map_while(|folder| fs_err::remove_dir(folder).ok()).for_each(drop);
            Ok(())
        })
        .await
    }

    async fn hold(&self, key: &Path) -> Result<Option<Box<dyn Any + Send + Sync>>> {
        self.with_locked_file(key, |_, file| Lock::acquire(&file, Access::Exclusive).map(|held| -> Option<Box<dyn Any + Send + Sync>> { Some(Box::new(held)) })).await
    }

    async fn is_held(&self, key: &Path) -> Result<Option<bool>> { self.with_locked_file(key, |_, file| Lock::is_held(&file).map(Some)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read_record(file: &std::path::Path) -> io::Result<Option<Stored>> {
    let contents = |mut held: fs_err::File| {
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes)?;
        let (bytes, modified) = (Bytes::from(bytes), Timestamp::try_from(held.metadata()?.modified()?).map_err(io::Error::other)?);
        Ok::<_, io::Error>(Stored { version: content_version(&bytes), modified, bytes })
    };
    existing(fs_err::File::open(file))?.map(contents).transpose()
}

fn content_version(bytes: &Bytes) -> UpdateVersion { UpdateVersion { e_tag: Some(hex::encode(Sha256::digest(bytes))), version: None } }
