use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::event::ModifyKind;
use notify::{Config, ErrorKind, Event, EventKind, EventKindMask, PollWatcher, RecommendedWatcher, RecursiveMode};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::{Instant, timeout_at};

use crate::source::{Baseline, WorkingTree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
#[debug("Watcher({})", root.display())]
pub struct Watcher {
    root: PathBuf,
    system: RecommendedWatcher,
    polling: PollWatcher,
    events: UnboundedReceiver<notify::Result<Event>>,
    baseline: Option<Arc<Baseline>>,
    names: BTreeSet<PathBuf>,
    watched: BTreeSet<PathBuf>,
    burst: Option<Range<Instant>>,
}

impl Watcher {
    const IS_RECURSIVE: bool = cfg!(target_os = "macos");

    pub fn open(root: &Path) -> notify::Result<Self> {
        let (sender, events) = unbounded_channel();
        let config = Config::default().with_event_kinds(EventKindMask::CORE).with_follow_symlinks(false);
        let system = <RecommendedWatcher as notify::Watcher>::new(sender.clone(), config.clone())?;
        let polling = PollWatcher::new(sender, config.with_poll_interval(Duration::from_secs(1)))?;
        let root = fs_err::canonicalize(root)?;
        let names = BTreeSet::from([root.clone()]);
        let mut watcher = Self { root, system, polling, events, baseline: None, names, watched: BTreeSet::new(), burst: None };
        watcher.register();
        Ok(watcher)
    }

    // --- [WATCHES]

    pub fn watch(&mut self, tree: &WorkingTree, names: impl IntoIterator<Item = PathBuf>) {
        self.baseline = Some(Arc::clone(tree.baseline()));
        self.names = names.into_iter().map(|name| self.root.join(name)).collect();
        self.register();
    }

    fn register(&mut self) {
        let folders = self.folders();
        if !folders.is_subset(&self.watched) {
            self.extend_burst();
        }
        self.watched.difference(&folders).for_each(|folder| drop(notify::Watcher::unwatch(&mut self.polling, folder).or_else(|_| notify::Watcher::unwatch(&mut self.system, folder))));
        for folder in folders.difference(&self.watched) {
            let mode = if Self::IS_RECURSIVE && *folder == self.root { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            let watching = notify::Watcher::watch(&mut self.system, folder, mode).or_else(|refusal| match refusal.kind {
                ErrorKind::PathNotFound => Ok(()),
                _ => notify::Watcher::watch(&mut self.polling, folder, mode),
            });
            drop(watching.inspect_err(|error| tracing::warn!(%error, folder = %folder.display(), "edits in this folder stay unseen")));
        }
        self.watched = folders;
    }

    fn forget(&mut self, folder: &Path) {
        if self.watched.contains(folder) {
            self.watched.retain(|watched| !watched.starts_with(folder));
        }
    }

    fn folders(&self) -> BTreeSet<PathBuf> {
        let is_folder = |place: &&Path| fs_err::metadata(place).is_ok_and(|metadata| metadata.is_dir());
        let around = self.names.iter().filter_map(|name| name.ancestors().find(is_folder));
        let read = self.baseline.iter().flat_map(|baseline| baseline.folders());
        around.chain(read).filter(|folder| !Self::IS_RECURSIVE || *folder == self.root || !folder.starts_with(&self.root)).map(Path::to_owned).collect()
    }

    // --- [EVENTS]

    pub async fn edited(&mut self) {
        const SILENCE: Duration = Duration::from_millis(50);
        const LONGEST: Duration = Duration::from_millis(500);
        loop {
            let event = match &self.burst {
                Some(burst) => timeout_at((burst.end + SILENCE).min(burst.start + LONGEST), self.events.recv()).await.ok().flatten(),
                None => self.events.recv().await,
            };
            let Some(event) = event else { break };
            if self.concerns(event) {
                self.extend_burst();
            }
        }
        self.register();
        self.burst = None;
    }

    fn extend_burst(&mut self) {
        let now = Instant::now();
        self.burst = Some(self.burst.take().map_or(now, |burst| burst.start)..now);
    }

    fn concerns(&mut self, event: notify::Result<Event>) -> bool {
        match event {
            Ok(event) if !event.need_rescan() => {
                let keeps_folders = matches!(event.kind, EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_)));
                event.paths.iter().filter(|_| !keeps_folders).for_each(|path| self.forget(path));
                event.paths.iter().any(|path| self.reads(path))
            }
            lost => {
                let folders = lost.err().map(|failure| failure.paths).filter(|folders| !folders.is_empty()).unwrap_or_else(|| self.watched.iter().cloned().collect());
                folders.iter().for_each(|folder| {
                    self.forget(folder);
                    drop(notify::Watcher::unwatch(&mut self.polling, folder));
                });
                true
            }
        }
    }

    fn reads(&self, path: &Path) -> bool { self.names.iter().any(|name| path.starts_with(name) || name.starts_with(path)) || self.baseline.as_ref().is_some_and(|baseline| baseline.reads(path)) }
}
