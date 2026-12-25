use core::future::pending;
use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::join_all;
use ignore::{DirEntry, WalkBuilder};
use notify::{Config, ErrorKind, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use zirbana_build::WorkingTree;
use zirbana_postgres::schema;

use crate::Language;

// --- [VALUES] --------------------------------------------------------------------------

const QUIET: Duration = Duration::from_millis(200);

const STORES: [&str; 2] = [".git", ".jj"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, PartialEq, Eq)]
struct Captured {
    tree: String,
    schemas: BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>,
}

#[derive(derive_more::Debug)]
#[debug("Edits")]
pub struct Edits {
    root: PathBuf,
    folders: BTreeSet<PathBuf>,
    seen: Captured,
    watcher: RecommendedWatcher,
    events: UnboundedReceiver<notify::Result<Event>>,
    is_partial: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Edits {
    pub async fn open(root: &Path) -> Option<Self> {
        Language::detect(root).await.ok()?;
        let (sender, events) = unbounded_channel();
        let watcher = RecommendedWatcher::new(sender, Config::default().with_event_kinds(EventKindMask::CORE).with_follow_symlinks(false));
        let watcher = watcher.inspect_err(|failure| tracing::warn!(error = %Report::new(failure), "could not watch the files of the checkout, so each edit needs another `up`")).ok()?;
        let mut opened = Self { root: root.to_owned(), folders: BTreeSet::new(), seen: Captured::default(), watcher, events, is_partial: false };
        opened.seen = opened.captured(&BTreeSet::new()).await;
        Some(opened)
    }

    pub async fn next(&mut self, applied: &BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>) {
        let folders = applied.keys().cloned().collect();
        self.seen.schemas = applied.iter().map(|(folder, files)| (folder.clone(), Arc::clone(self.seen.schemas.get(folder).unwrap_or(files)))).collect();
        self.seen = loop {
            match self.settled(&folders).await {
                read if read == self.seen => self.written().await,
                read => break read,
            }
        };
    }

    async fn settled(&mut self, schemas: &BTreeSet<PathBuf>) -> Captured {
        let mut read = self.captured(schemas).await;
        loop {
            sleep(QUIET).await;
            match self.captured(schemas).await {
                again if again == read => break again,
                again => read = again,
            }
        }
    }

    async fn written(&mut self) {
        let Self { folders, events, .. } = self;
        let is_captured = |path: &PathBuf| iter::chain([path.as_path()], path.parent()).any(|place| folders.contains(place));
        loop {
            match events.recv().await {
                Some(Ok(event)) if !event.need_rescan() && !event.paths.iter().any(is_captured) => (),
                Some(_) => break,
                None => pending().await,
            }
        }
    }

    async fn captured(&mut self, schemas: &BTreeSet<PathBuf>) -> Captured {
        while self.events.try_recv().is_ok() {}
        let folders = schemas.iter().map(|folder| self.root.join(folder)).collect::<Vec<_>>();
        self.watch(&folders).await;
        let reading = join_all(schemas.iter().map(async |folder| (folder.clone(), Arc::new(schema::read(&self.root.join(folder)).await.unwrap_or_default()))));
        let (tree, read) = tokio::join!(WorkingTree::read(&self.root), reading);
        Captured { tree: tree.map_or_else(|failure| Report::new(failure).to_string(), |working| working.tree().to_string()), schemas: read.into_iter().collect() }
    }

    async fn watch(&mut self, schemas: &[PathBuf]) {
        let (root, named) = (self.root.clone(), schemas.to_vec());
        let listing = spawn_blocking(move || {
            let is_versioned = root.ancestors().any(|folder| STORES.iter().any(|store| fs_err::exists(folder.join(store)).unwrap_or(false)));
            let is_source = |entry: &DirEntry| STORES.iter().all(|store| entry.file_name() != *store);
            let own = WalkBuilder::new(&root).hidden(false).ignore(false).require_git(is_versioned).filter_entry(is_source).build();
            let named = named.iter().map(|folder| WalkBuilder::new(folder).standard_filters(false).follow_links(true).build());
            let entries = iter::chain([own], named).flatten().filter_map(Result::ok);
            entries.filter(|entry| entry.file_type().is_some_and(|kind| kind.is_dir())).map(DirEntry::into_path).collect::<BTreeSet<_>>()
        });
        self.folders = listing.await.unwrap_or_default();
        let (watched, mode) = cfg_select! {
            target_os = "macos" => (iter::chain([&self.root], schemas), RecursiveMode::Recursive),
            _ => (&self.folders, RecursiveMode::NonRecursive),
        };
        let refused = watched.into_iter().filter_map(|folder| self.watcher.watch(folder, mode).err()).filter(|failure| !matches!(failure.kind, ErrorKind::PathNotFound)).collect::<Vec<_>>();
        if let Some(failure) = refused.first().filter(|_| !self.is_partial) {
            tracing::warn!(error = %Report::new(failure), "could not watch every folder of the checkout, so some edits need another `up`");
        }
        self.is_partial = !refused.is_empty();
    }
}
