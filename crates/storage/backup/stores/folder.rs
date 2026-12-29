use core::{future::ready, num::NonZero};
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::{Builder, TempDir};
use tokio::task::spawn_blocking;
use walkdir::WalkDir;
use zirbana_accounts::{Company, Provider, ProviderError, Refusal, http::parse};
use zirbana_filesystem::{existing, replacement::create_folder};
use zirbana_object_storage::transfers::Uploaded;

use super::{Backend, Object, Store, Upload};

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
    pub fn folder(root: PathBuf) -> Self { Self(Arc::new(Folder { root })) }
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

    fn metadata_limit(&self) -> usize { usize::MAX }

    fn can_discard_unfinished(&self) -> bool { true }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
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
                .filter_map(|object| object.and_then(|(key, file)| Ok(existing(modified(&file))?.map(|received| (key, received)))).transpose())
                .collect()
        };
        blocking("list the archives", listing).await
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> { Ok(self.list(prefix).await?.into_iter().map(|(key, _)| (key, None)).collect()) }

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
        blocking("read the archive's metadata", reading).await
    }

    async fn create(&self, key: &str, Upload { file, metadata, retain_until, .. }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        self.require_unlocked(key, retain_until)?;
        let (object, stage, file) = (self.object(key, None)?, self.stage(key), file.to_owned());
        let metadata = metadata.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect::<HashMap<_, _>>();
        let saving = move || {
            let staged = stage()?;
            let [contents, description] = [CONTENTS, METADATA].map(|name| staged.path().join(name));
            fs_err::copy(file, &contents)?;
            fs_err::write(&description, serde_json::to_vec(&metadata)?)?;
            [contents.as_path(), description.as_path(), staged.path()].into_iter().try_for_each(sync)?;
            let folder = parent(&object);
            create_folder(folder)?;
            match fs_err::rename(staged.path(), &object) {
                Err(error) if matches!(error.kind(), ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty) => Ok(Uploaded::Held),
                answer => {
                    answer?;
                    drop(staged.keep());
                    sync(folder).map(|()| Uploaded::Stored { version: None })
                }
            }
        };
        blocking("save the archive", saving).await
    }

    async fn create_empty(&self, key: &str) -> Result<(), ProviderError> {
        let object = self.object(key, None)?;
        let creating = move || {
            let folder = parent(&object);
            create_folder(folder)?;
            fs_err::File::create(&object)?;
            sync(folder)
        };
        blocking("create an empty object", creating).await
    }

    async fn download(&self, key: &str, version: Option<&str>, mut file: File) -> Result<bool, ProviderError> {
        let contents = self.object(key, version)?.join(CONTENTS);
        let copying = move || {
            let Some(mut contents) = existing(fs_err::File::open(contents))? else { return Ok(false) };
            io::copy(&mut contents, &mut file).map(|_| true)
        };
        blocking("read the archive", copying).await
    }

    async fn discard_unfinished(
        &self,
        prefix: &str,
        select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync),
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(String, ProviderError)>, ProviderError> {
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

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let (object, stage) = (self.object(key, version)?, self.stage(key));
        let removing = move || match existing(fs_err::symlink_metadata(&object))? {
            None => Ok(()),
            Some(metadata) if metadata.is_dir() => {
                let removed = stage()?;
                existing(fs_err::rename(&object, removed.path().join(CONTENTS)))?;
                sync(parent(&object))?;
                removed.close()
            }
            Some(_) => existing(fs_err::remove_file(&object)).map(drop),
        };
        blocking("delete the archive", removing).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn blocking<T: Send + 'static>(operation: &'static str, work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, ProviderError> {
    spawn_blocking(work).await.map_err(io::Error::from).flatten().map_err(ProviderError::sdk(PROVIDER, operation))
}

fn parent(object: &Path) -> &Path { object.parent().unwrap_or(object) }

fn modified(file: &Path) -> io::Result<Timestamp> { fs_err::metadata(file)?.modified().and_then(|time: SystemTime| Timestamp::try_from(time).map_err(io::Error::other)) }

fn sync(path: &Path) -> io::Result<()> { fs_err::File::open(path)?.sync_all() }
