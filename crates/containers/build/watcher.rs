use core::future::pending;
use core::iter;
use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::event::ModifyKind;
use notify::{Config, ErrorKind, Event, EventKind, EventKindMask, PathOp, PollWatcher, RecommendedWatcher, UpdatePathsError};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::{Instant, timeout_at};

use crate::source::{Baseline, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const IS_RECURSIVE: bool = cfg!(target_os = "macos");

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

    pub fn watch(&mut self, tree: &WorkingTree, names: impl IntoIterator<Item = PathBuf>) {
        self.baseline = Some(Arc::clone(tree.baseline()));
        self.names = names.into_iter().map(|name| self.root.join(name)).collect();
        self.register();
    }

    pub async fn edited(&mut self) {
        const SILENCE: Duration = Duration::from_millis(50);
        const LONGEST: Duration = Duration::from_millis(500);
        loop {
            let event = match &self.burst {
                Some(burst) => timeout_at((burst.end + SILENCE).min(burst.start + LONGEST), self.events.recv()).await.ok().flatten(),
                None => match self.events.recv().await {
                    None => pending().await,
                    event => event,
                },
            };
            match event {
                Some(event) if self.concerns(&event) => self.extend_burst(),
                Some(_) => (),
                None => break,
            }
        }
        self.register();
        self.burst = None;
    }

    fn extend_burst(&mut self) {
        let now = Instant::now();
        self.burst = Some(self.burst.take().map_or(now, |burst| burst.start)..now);
    }

    // --- [EVENTS]

    fn concerns(&mut self, event: &notify::Result<Event>) -> bool {
        match event {
            Ok(event) if event.need_rescan() => {
                self.watched.clear();
                true
            }
            Ok(Event { kind: EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_)), paths, .. }) => paths.iter().any(|path| self.reads(path)),
            Ok(Event { paths, .. }) => {
                paths.iter().for_each(|path| self.forget(path));
                paths.iter().any(|path| self.reads(path))
            }
            Err(failure) if failure.paths.is_empty() => {
                self.watched.clear();
                true
            }
            Err(failure) => {
                failure.paths.iter().for_each(|path| {
                    self.forget(path);
                    drop(notify::Watcher::unwatch(&mut self.polling, path));
                });
                true
            }
        }
    }

    fn reads(&self, path: &Path) -> bool { self.names.iter().any(|name| path.starts_with(name) || name.starts_with(path)) || self.baseline.as_ref().is_some_and(|baseline| baseline.reads(path)) }

    // --- [WATCHES]

    fn forget(&mut self, folder: &Path) {
        if self.watched.contains(folder) {
            self.watched.retain(|watched| !watched.starts_with(folder));
        }
    }

    fn register(&mut self) {
        let folders = self.folders();
        if !folders.is_subset(&self.watched) {
            self.extend_burst();
        }
        let watch = |folder: &PathBuf| if IS_RECURSIVE && *folder == self.root { PathOp::watch_recursive(folder) } else { PathOp::watch_non_recursive(folder) };
        let left = self.watched.difference(&folders).filter(|folder| notify::Watcher::unwatch(&mut self.polling, folder).is_err()).map(PathOp::unwatch);
        let mut operations = Some(left.chain(folders.difference(&self.watched).map(watch)).collect());
        let refusals = iter::from_fn(|| {
            let UpdatePathsError { source, origin, remaining, .. } = notify::Watcher::update_paths(&mut self.system, operations.take()?).err()?;
            let refused = match (&source.kind, origin) {
                (_, None) => folders.iter().map(watch).collect(),
                (ErrorKind::MaxFilesWatch, Some(refused)) => iter::once(refused).chain(remaining).collect(),
                (ErrorKind::PathNotFound, Some(_)) | (_, Some(PathOp::Unwatch(_))) => {
                    operations = Some(remaining);
                    Vec::new()
                }
                (_, Some(refused)) => {
                    operations = Some(remaining);
                    vec![refused]
                }
            };
            Some((source, refused))
        });
        for (refusal, refused) in refusals.collect::<Vec<_>>() {
            refused.into_iter().for_each(|operation| {
                let folder = operation.as_path().to_owned();
                tracing::debug!(error = %refusal, folder = %folder.display(), "the system refuses to watch this folder, so it is read every second");
                if let Err(UpdatePathsError { source, .. }) = notify::Watcher::update_paths(&mut self.polling, vec![operation]) {
                    tracing::warn!(error = %source, folder = %folder.display(), "edits in this folder stay unseen");
                }
            });
        }
        self.watched = folders;
    }

    fn folders(&self) -> BTreeSet<PathBuf> {
        let is_folder = |place: &&Path| fs_err::metadata(place).is_ok_and(|metadata| metadata.is_dir());
        let around = self.names.iter().filter_map(|name| name.ancestors().find(is_folder));
        let read = self.baseline.iter().flat_map(|baseline| baseline.folders());
        around.chain(read).filter(|folder| !IS_RECURSIVE || *folder == self.root || !folder.starts_with(&self.root)).map(Path::to_owned).collect()
    }
}
