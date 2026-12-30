use core::any::Any;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read};
use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt};
use jiff::Timestamp;
use notify::{Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use object_store::{Error, Result, UpdateVersion, path::Path};
use sha2::{Digest, Sha256};
use tokio::{sync::watch, task};
use walkdir::{FileType, WalkDir};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, LockFile};

use super::{Locks, Store, Stored, failed};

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
            let _lock = LockFile::new(root.join(LOCK_FILE)).lock(Access::Exclusive)?;
            work(root, file)
        })
        .await
    }
}

#[async_trait]
impl Store for Files {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.with_file(key, |_, file| read_record(&file)).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let (written, at) = (key.clone(), at.cloned());
        self.with_locked_file(key, move |root, file| {
            let unchanged = read_record(&file)?.map(|stored| stored.version) == at;
            let replaced = unchanged.then(|| zirbana_filesystem::replace(&file, Some(0o600), bytes.as_ref()).map(|()| content_version(&bytes)));
            Ok(replaced.transpose()?.inspect(|_| announce(root, &written)))
        })
        .await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.with_file(prefix, |root, folder| keys(root, WalkDir::new(folder), |kind| !kind.is_dir())).await }

    async fn folders(&self, prefix: &Path) -> Result<BTreeSet<Path>> { self.with_file(prefix, |root, folder| keys(root, WalkDir::new(folder).max_depth(1), FileType::is_dir)).await }

    async fn remove(&self, key: &Path) -> Result<()> {
        let removed = key.clone();
        self.with_locked_file(key, move |root, file| {
            existing(fs_err::remove_file(&file))?.into_iter().for_each(|()| announce(root, &removed));
            file.ancestors().skip(1).take_while(|folder| *folder != root).map_while(|folder| fs_err::remove_dir(folder).ok()).for_each(drop);
            Ok(())
        })
        .await
    }

    async fn watch(&self, prefix: &Path) -> Result<BoxStream<'static, ()>> {
        let (sender, changes) = watch::channel(());
        let watching = self.with_locked_file(prefix, |root, _| {
            let config = Config::default().with_event_kinds(EventKindMask::CORE);
            let watched = RecommendedWatcher::new(move |_: notify::Result<Event>| sender.send_replace(()), config).and_then(|mut watcher| {
                watcher.watch(&root.join(LOCK_FILE), RecursiveMode::NonRecursive)?;
                Ok(watcher)
            });
            watched.map_err(io::Error::other)
        });
        let written = stream::unfold((watching.await?, changes), async |(watcher, mut changes)| {
            changes.changed().await.ok()?;
            Some(((), (watcher, changes)))
        });
        Ok(written.boxed())
    }

    async fn time(&self, _trial: &Path) -> Result<Timestamp> { Ok(Timestamp::now()) }

    fn locks(&self) -> Option<&dyn Locks> { Some(self) }
}

#[async_trait]
impl Locks for Files {
    async fn lock(&self, key: &Path) -> Result<Box<dyn Any + Send + Sync>> {
        self.with_locked_file(key, |_, file| LockFile::new(file).lock(Access::Exclusive).map(|lock| -> Box<dyn Any + Send + Sync> { Box::new(lock) })).await
    }

    async fn is_locked(&self, key: &Path) -> Result<bool> { self.with_locked_file(key, |_, file| LockFile::new(file).is_locked()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read_record(file: &std::path::Path) -> io::Result<Option<Stored>> {
    let contents = |mut file: fs_err::File| {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let (bytes, modified) = (Bytes::from(bytes), Timestamp::try_from(file.metadata()?.modified()?).map_err(io::Error::other)?);
        Ok::<_, io::Error>(Stored { version: content_version(&bytes), modified, bytes })
    };
    existing(fs_err::File::open(file))?.map(contents).transpose()
}

fn keys<C: FromIterator<Path>>(root: &std::path::Path, tree: WalkDir, is_listed: fn(&FileType) -> bool) -> io::Result<C> {
    let entries = tree.min_depth(1).into_iter().filter(|entry| !matches!(entry, Err(absent) if absent.io_error().is_some_and(|source| source.kind() == ErrorKind::NotFound)));
    let listed = entries.filter(|entry| entry.as_ref().map_or(true, |entry| is_listed(&entry.file_type())));
    let keys = listed.filter_map(|entry| entry.map(|entry| Path::parse(entry.path().strip_prefix(root).ok()?.to_str()?).ok()).transpose());
    let is_internal = |key: &Path| key.filename().is_some_and(|name| name == LOCK_FILE || name.starts_with(STAGED));
    Ok(keys.filter(|key| !key.as_ref().is_ok_and(is_internal)).collect::<Result<_, walkdir::Error>>()?)
}

fn announce(root: &std::path::Path, key: &Path) { drop(fs_err::write(root.join(LOCK_FILE), key.as_ref())); }

fn content_version(bytes: &Bytes) -> UpdateVersion { UpdateVersion { e_tag: Some(hex::encode(Sha256::digest(bytes))), version: None } }
