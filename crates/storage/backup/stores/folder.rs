use core::{future::ready, num::NonZero};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::{Builder, TempDir};
use tokio::task::spawn_blocking;
use walkdir::WalkDir;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_filesystem::existing;
use zirbana_filesystem::replacement::{Occupied, create_folder, rename};

use super::{Backend, DELETE, DOWNLOAD, LIST, Object, ObjectVersion, READ, Store, UPLOAD, Upload, Versions, occupied};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Other("The archive folder");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Folder {
    root: PathBuf,
}

impl Folder {
    const CONTENTS: &str = "contents";
    const METADATA: &str = "metadata";
    const UNFINISHED: &str = ".unfinished";

    fn object(&self, key: &str, version: Option<&str>) -> Result<PathBuf, ProviderError> {
        version.is_none().ok_or_else(|| PROVIDER.refuse(key, Refusal::Unsupported("it keeps no versions")))?;
        key.split('/').all(|name| !matches!(name, "" | "." | ".." | Self::UNFINISHED)).ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its key leaves the folder")))?;
        Ok(self.root.join(key))
    }

    fn staging(&self, prefix: &str) -> PathBuf { self.root.join(Self::UNFINISHED).join(prefix) }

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

    async fn list(&self, prefix: &str, _: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        let root = self.root.clone();
        let folder = prefix.strip_suffix('/').map_or_else(|| Ok(root.clone()), |folder| self.object(folder, None))?;
        let listing = move || {
            WalkDir::new(folder)
                .into_iter()
                .filter_map(|entry| existing(entry.map_err(io::Error::from)).transpose())
                .filter_ok(|entry| entry.file_name() == Self::METADATA)
                .filter_map_ok(|entry| Some((entry.path().parent()?.strip_prefix(&root).ok()?.to_str()?.to_owned(), entry.into_path())))
                .filter_map(|object| object.and_then(|(key, file)| Ok(existing(modified(&file))?.map(|received| ObjectVersion { key, version: None, received }))).transpose())
                .collect()
        };
        blocking(LIST, listing).await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let object = self.object(key, version)?;
        let reading = move || {
            let contents = existing(fs_err::metadata(object.join(Self::CONTENTS)))?;
            let record = existing(fs_err::read(object.join(Self::METADATA)))?;
            Ok(record.map(|record| {
                let bytes = contents.as_ref().map_or(0, Metadata::len);
                Object { version: None, bytes, record: contents.map(|_| String::from_utf8_lossy(&record).into_owned()), hold: None }
            }))
        };
        blocking(READ, reading).await
    }

    async fn create(&self, key: &str, Upload { file, record, retain_until, .. }: Upload<'_>) -> Result<Option<String>, ProviderError> {
        OptionFuture::from(retain_until.map(|until| self.retain_until(key, None, until))).await.transpose()?;
        let (object, stage, file) = (self.object(key, None)?, self.stage(key), file.to_owned());
        let saving = move || {
            let staged = stage()?;
            fs_err::copy(file, staged.path().join(Self::CONTENTS))?;
            fs_err::write(staged.path().join(Self::METADATA), record.unwrap_or_default())?;
            match rename(staged.path(), &object, Occupied::Refuse) {
                Err(taken) if taken.kind() == ErrorKind::AlreadyExists => Ok(false),
                renamed => {
                    renamed?;
                    drop(staged.keep());
                    Ok(true)
                }
            }
        };
        blocking(UPLOAD, saving).await?.ok_or_else(|| occupied(PROVIDER)).map(|()| None)
    }

    async fn download(&self, key: &str, version: Option<&str>, mut file: File) -> Result<bool, ProviderError> {
        let contents = self.object(key, version)?.join(Self::CONTENTS);
        let copying = move || {
            let Some(mut contents) = existing(fs_err::File::open(contents))? else { return Ok(false) };
            io::copy(&mut contents, &mut file).map(|_| true)
        };
        blocking(DOWNLOAD, copying).await
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let (object, stage) = (self.object(key, version)?, self.stage(key));
        let removing = move || {
            let removed = stage()?;
            existing(rename(&object, &removed.path().join(Self::CONTENTS), Occupied::Refuse))?;
            removed.close()
        };
        blocking(DELETE, removing).await
    }

    async fn discard(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), concurrency: NonZero<usize>) -> Result<Vec<ProviderError>, ProviderError> {
        let folder = self.staging(prefix);
        let listing = move || {
            let staged = existing(fs_err::read_dir(folder))?.into_iter().flatten().map(|entry| {
                let path = entry?.path();
                let received = [existing(modified(&path))?, existing(modified(&path.join(Self::CONTENTS)))?].into_iter().flatten().max();
                Ok(received.map(|received| (path, received)))
            });
            staged.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()
        };
        let staged = blocking("list the unfinished archives", listing).await?;
        let abandoned = staged.into_iter().filter(|(path, received)| path.file_stem().and_then(OsStr::to_str).is_some_and(|name| select(&format!("{prefix}{name}"), *received))).collect::<Vec<_>>();
        let deletions = stream::iter(abandoned).map(async |(path, _)| blocking("delete an unfinished archive", move || existing(fs_err::remove_dir_all(path)).map(drop)).await.err());
        Ok(deletions.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Store {
    pub fn folder(root: PathBuf) -> Self { Self::new(Folder { root }) }
}

async fn blocking<T: Send + 'static>(operation: &'static str, work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, ProviderError> {
    spawn_blocking(work).await.map_err(io::Error::from).flatten().map_err(ProviderError::sdk(PROVIDER, operation))
}

fn modified(file: &Path) -> io::Result<Timestamp> { fs_err::metadata(file)?.modified().and_then(|time: SystemTime| Timestamp::try_from(time).map_err(io::Error::other)) }
