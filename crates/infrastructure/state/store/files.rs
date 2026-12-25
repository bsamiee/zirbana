use core::any::Any;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use jiff::Timestamp;
use object_store::path::Path;
use object_store::{Error, Result, UpdateVersion};
use sha2::{Digest, Sha256};
use tokio::task;
use walkdir::WalkDir;
use zirbana_filesystem::locks::{Access, Lock};

use super::{Store, Stored, failed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{}", root.display())]
pub struct Files {
    root: Arc<std::path::Path>,
}

impl Files {
    #[must_use]
    pub fn new(root: PathBuf) -> Self { Self { root: root.into() } }

    async fn blocking<T: Send + 'static>(&self, key: &Path, work: impl FnOnce(&std::path::Path, PathBuf) -> io::Result<T> + Send + 'static) -> Result<T> {
        let (root, file) = (Arc::clone(&self.root), self.root.join(key.as_ref()));
        task::spawn_blocking(move || work(&root, file)).await?.map_err(|source| match source.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Error::PermissionDenied { path: key.to_string(), source: source.into() },
            _ => failed("file", source),
        })
    }
}

#[async_trait]
impl Store for Files {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.blocking(key, |_, file| read(&file)).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let at = at.cloned();
        let write = move |root: &std::path::Path, file: PathBuf| {
            let _writing = Lock::acquire(&root.join("lock"), Access::Exclusive)?;
            let unchanged = read(&file)?.map(|found| found.version) == at;
            unchanged.then(|| zirbana_filesystem::replace(&file, 0o600, bytes.as_ref()).map(|()| version(&bytes))).transpose()
        };
        self.blocking(key, write).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        let list = |root: &std::path::Path, folder: PathBuf| {
            let entries = WalkDir::new(folder).into_iter().filter(|entry| !matches!(entry, Err(absent) if absent.io_error().is_some_and(|source| source.kind() == ErrorKind::NotFound)));
            let files = entries.filter(|entry| !entry.as_ref().is_ok_and(|entry| entry.file_type().is_dir()));
            files.map(|entry| Ok(Path::from_iter(entry?.path().strip_prefix(root).map_err(io::Error::other)?.iter().filter_map(|part| part.to_str())))).collect()
        };
        self.blocking(prefix, list).await
    }

    async fn remove(&self, key: &Path) -> Result<()> {
        let remove = |root: &std::path::Path, file: PathBuf| {
            let _writing = Lock::acquire(&root.join("lock"), Access::Exclusive)?;
            match fs_err::remove_file(&file) {
                Err(source) if source.kind() != ErrorKind::NotFound => Err(source),
                _ => {
                    let emptied = file.ancestors().skip(1).take_while(|folder| *folder != root).map_while(|folder| fs_err::remove_dir(folder).ok());
                    emptied.for_each(drop);
                    Ok(())
                }
            }
        };
        self.blocking(key, remove).await
    }

    async fn hold(&self, key: &Path) -> Result<Option<Box<dyn Any + Send + Sync>>> {
        let hold = |root: &std::path::Path, file: PathBuf| {
            let _writing = Lock::acquire(&root.join("lock"), Access::Exclusive)?;
            Lock::acquire(&file, Access::Exclusive).map(|held| -> Option<Box<dyn Any + Send + Sync>> { Some(Box::new(held)) })
        };
        self.blocking(key, hold).await
    }

    async fn is_held(&self, key: &Path) -> Result<Option<bool>> { self.blocking(key, |_, file| Lock::is_held(&file).map(Some)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read(file: &std::path::Path) -> io::Result<Option<Stored>> {
    match fs_err::read(file) {
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(None),
        contents => {
            let bytes = Bytes::from(contents?);
            let modified = Timestamp::try_from(fs_err::metadata(file)?.modified()?).map_err(io::Error::other)?;
            Ok(Some(Stored { version: version(&bytes), modified, bytes }))
        }
    }
}

fn version(bytes: &Bytes) -> UpdateVersion { UpdateVersion { e_tag: Some(hex::encode(Sha256::digest(bytes))), version: None } }
