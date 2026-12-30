use core::{future::ready, num::NonZero};
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::{Builder, TempDir};
use tokio::task::spawn_blocking;
use tokio_util::task::TaskTracker;
use walkdir::WalkDir;
use zirbana_accounts::{Company, Provider, ProviderError, Refusal, http::parse};
use zirbana_filesystem::replacement::{Occupied, create_folder, rename};
use zirbana_filesystem::{existing, replace};

use super::{Backend, Creation, DELETE, DOWNLOAD, LIST, Object, ObjectVersion, READ, Removal, Store, UPLOAD, UnfinishedUploads, Upload, Versions};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Other(&Company { name: "The archive folder", .. });
const CONTENTS: &str = "contents";
const METADATA: &str = "metadata.json";
const UNFINISHED: &str = ".unfinished";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Folder {
    root: PathBuf,
}

impl Store {
    #[must_use]
    pub fn folder(root: PathBuf) -> Self { Self::new(Folder { root }) }
}

impl Folder {
    fn object(&self, key: &str, version: Option<&str>) -> Result<PathBuf, ProviderError> {
        version.is_none().ok_or_else(|| PROVIDER.refuse(key, Refusal::Unsupported("it keeps no versions")))?;
        key.split('/').all(|name| !matches!(name, "" | "." | ".." | UNFINISHED)).ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its key leaves the folder")))?;
        Ok(self.root.join(key))
    }

    fn staging(&self, prefix: &str) -> PathBuf { self.root.join(UNFINISHED).join(prefix) }

    fn stage(&self, key: &str) -> impl FnOnce() -> io::Result<TempDir> + Send + use<> {
        let (prefix, name) = key.rsplit_once('/').unwrap_or(("", key));
        let (folder, name) = (self.staging(prefix), format!("{name}."));
        move || {
            create_folder(&folder)?;
            Builder::new().prefix(&name).tempdir_in(folder)
        }
    }
}

#[async_trait]
impl Backend for Folder {
    fn provider(&self) -> Provider { PROVIDER }

    fn unfinished_uploads(&self) -> Option<&dyn UnfinishedUploads> { Some(self) }

    async fn list(&self, prefix: &str, _: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        let root = self.root.clone();
        let folder = prefix.strip_suffix('/').map_or_else(|| Ok(root.clone()), |folder| self.object(folder, None))?;
        let listing = move || {
            WalkDir::new(folder)
                .into_iter()
                .filter_map(|entry| existing(entry.map_err(io::Error::from)).transpose())
                .filter_ok(|entry| entry.file_type().is_file() && entry.file_name() != CONTENTS)
                .filter_map_ok(|entry| {
                    let object = entry.path().parent().filter(|_| entry.file_name() == METADATA).unwrap_or(entry.path());
                    Some((object.strip_prefix(&root).ok()?.to_str()?.to_owned(), entry.into_path()))
                })
                .filter_map(|object| object.and_then(|(key, file)| Ok(existing(modified(&file))?.map(|received| ObjectVersion { key, version: None, received }))).transpose())
                .collect()
        };
        blocking(LIST, listing).await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let object = self.object(key, version)?;
        let reading = move || {
            let contents = existing(fs_err::metadata(object.join(CONTENTS)))?;
            let metadata = existing(fs_err::read(object.join(METADATA)))?;
            Ok(metadata.map(|metadata| Object {
                version: None,
                bytes: contents.as_ref().map_or(0, Metadata::len),
                metadata: contents.and_then(|_| parse(&metadata).ok()).unwrap_or_default(),
                hold: None,
            }))
        };
        blocking(READ, reading).await
    }

    async fn create(&self, key: &str, Upload { file, metadata, .. }: Upload<'_>, _: &TaskTracker) -> Result<Creation, ProviderError> {
        let (object, stage, file) = (self.object(key, None)?, self.stage(key), file.to_owned());
        let saving = move || {
            let staged = stage()?;
            fs_err::copy(file, staged.path().join(CONTENTS))?;
            fs_err::write(staged.path().join(METADATA), serde_json::to_vec(&metadata)?)?;
            match rename(staged.path(), &object, Occupied::Refuse) {
                Err(occupied) if occupied.kind() == ErrorKind::AlreadyExists => Ok(Creation::Exists),
                renamed => {
                    renamed?;
                    drop(staged.keep());
                    Ok(Creation::Stored { version: None })
                }
            }
        };
        blocking(UPLOAD, saving).await
    }

    async fn create_empty(&self, key: &str, _: &TaskTracker) -> Result<(), ProviderError> {
        let object = self.object(key, None)?;
        blocking("create an empty object", move || replace(&object, None, io::empty())).await
    }

    async fn download(&self, key: &str, version: Option<&str>, mut file: File) -> Result<bool, ProviderError> {
        let contents = self.object(key, version)?.join(CONTENTS);
        let copying = move || {
            let Some(mut contents) = existing(fs_err::File::open(contents))? else { return Ok(false) };
            io::copy(&mut contents, &mut file).map(|_| true)
        };
        blocking(DOWNLOAD, copying).await
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError> {
        let (object, stage) = (self.object(key, version)?, self.stage(key));
        let removing = move || match existing(fs_err::symlink_metadata(&object))? {
            None => Ok(()),
            Some(metadata) if metadata.is_dir() => {
                let removed = stage()?;
                existing(rename(&object, &removed.path().join(CONTENTS), Occupied::Refuse))?;
                removed.close()
            }
            Some(_) => existing(fs_err::remove_file(&object)).map(drop),
        };
        blocking(DELETE, removing).await.map(|()| Removal::Deleted)
    }
}

#[async_trait]
impl UnfinishedUploads for Folder {
    async fn discard(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), concurrency: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        let folder = self.staging(prefix);
        let listing = move || {
            let staged = existing(fs_err::read_dir(folder))?.into_iter().flatten().map(|entry| {
                let path = entry?.path();
                let received = [existing(modified(&path))?, existing(modified(&path.join(CONTENTS)))?].into_iter().flatten().max();
                Ok(received.map(|received| (path, received)))
            });
            staged.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()
        };
        let staged = blocking("list the unfinished archives", listing).await?;
        let selected = staged.into_iter().filter_map(|(path, received)| {
            let key = format!("{prefix}{}", path.file_stem()?.to_str()?);
            select(&key, received).then_some((key, path))
        });
        let deletions = stream::iter(selected).map(async |(key, path)| {
            let deleted = blocking("delete an unfinished archive", move || existing(fs_err::remove_dir_all(path)).map(drop)).await;
            deleted.err().map(|failure| (key, failure))
        });
        Ok(deletions.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn blocking<T: Send + 'static>(operation: &'static str, work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, ProviderError> {
    spawn_blocking(work).await.map_err(io::Error::from).flatten().map_err(ProviderError::sdk(PROVIDER, operation))
}

fn modified(file: &Path) -> io::Result<Timestamp> { fs_err::metadata(file)?.modified().and_then(|time: SystemTime| Timestamp::try_from(time).map_err(io::Error::other)) }
