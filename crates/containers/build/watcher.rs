use core::future::pending;
use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use notify::event::ModifyKind;
use notify::{Config, ErrorKind, Event, EventKind, EventKindMask, PathOp, PollWatcher, RecommendedWatcher, UpdatePathsError};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::{Instant, timeout_at};

use crate::source::WorkingTree;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
#[debug("Watcher({})", root.display())]
pub struct Watcher {
    root: PathBuf,
    notified: RecommendedWatcher,
    polled: PollWatcher,
    events: UnboundedReceiver<notify::Result<Event>>,
    folders: BTreeSet<PathBuf>,
    names: BTreeSet<PathBuf>,
    watched: BTreeSet<PathBuf>,
    refused: BTreeSet<PathBuf>,
    is_edited: bool,
}

impl Watcher {
    pub fn open(root: &Path) -> notify::Result<Self> {
        let (sender, events) = unbounded_channel();
        let config = Config::default().with_event_kinds(EventKindMask::CORE).with_follow_symlinks(false);
        let notified = <RecommendedWatcher as notify::Watcher>::new(sender.clone(), config.clone())?;
        let polled = PollWatcher::new(sender, config.with_poll_interval(Duration::from_secs(1)))?;
        let root = fs_err::canonicalize(root)?;
        let folders = BTreeSet::from([root.clone()]);
        let mut watcher = Self { root, notified, polled, events, folders, names: BTreeSet::new(), watched: BTreeSet::new(), refused: BTreeSet::new(), is_edited: false };
        watcher.register();
        Ok(watcher)
    }

    pub fn watch(&mut self, tree: &WorkingTree, names: impl IntoIterator<Item = PathBuf>) {
        self.folders.clone_from(tree.folders());
        self.names = names.into_iter().map(|name| self.root.join(name)).collect();
        self.register();
    }

    pub async fn edited(&mut self) {
        const SILENCE: Duration = Duration::from_millis(50);
        const LONGEST: Duration = Duration::from_millis(500);
        while !self.is_edited {
            let Some(event) = self.events.recv().await else { return pending().await };
            self.is_edited = self.concerns(event);
        }
        let longest = Instant::now() + LONGEST;
        let mut silent = Instant::now() + SILENCE;
        while let Ok(Some(event)) = timeout_at(silent.min(longest), self.events.recv()).await {
            if self.concerns(event) {
                silent = Instant::now() + SILENCE;
            }
        }
        self.register();
        self.is_edited = false;
    }

    fn concerns(&mut self, event: notify::Result<Event>) -> bool {
        let Self { folders, names, watched, polled, refused, .. } = self;
        let Event { kind, paths, .. } = match event {
            Ok(event) if event.need_rescan() => {
                watched.clear();
                return true;
            }
            Ok(event) => event,
            Err(failure) => {
                let lost = refused.extract_if(.., |folder| failure.paths.is_empty() || failure.paths.contains(folder));
                lost.for_each(|folder| drop(notify::Watcher::unwatch(polled, &folder)));
                watched.retain(|folder| !failure.paths.is_empty() && !failure.paths.contains(folder));
                return true;
            }
        };
        if !matches!(kind, EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))) {
            watched.retain(|folder| !paths.iter().any(|path| folder.starts_with(path)));
        }
        paths.iter().any(|path| {
            let is_named = names.iter().any(|name| path.starts_with(name) || name.starts_with(path));
            is_named || iter::chain([path.as_path()], path.parent()).any(|place| folders.contains(place))
        })
    }

    fn register(&mut self) {
        let is_folder = |place: &&Path| fs_err::metadata(place).is_ok_and(|metadata| metadata.is_dir());
        let around = self.names.iter().filter_map(|name| name.ancestors().find(is_folder)).map(Path::to_owned);
        let places = around.chain(self.folders.iter().cloned()).collect::<BTreeSet<_>>();
        let (root, is_recursive) = (&self.root, cfg!(target_os = "macos"));
        let own = |place: &&PathBuf| !is_recursive || *place == root || !place.starts_with(root);
        let watch = |place: &PathBuf| if is_recursive && place == root { PathOp::watch_recursive(place) } else { PathOp::watch_non_recursive(place) };
        let left = self.watched.difference(&places).filter(own).filter(|place| !self.refused.contains(*place)).map(PathOp::unwatch);
        let entered = places.difference(&self.watched).filter(own).filter(|place| !self.refused.contains(*place)).map(watch);
        let mut operations = left.chain(entered).collect::<Vec<_>>();
        self.refused.extract_if(.., |place| !places.contains(place)).for_each(|place| drop(notify::Watcher::unwatch(&mut self.polled, &place)));
        while let Err(UpdatePathsError { source, origin, remaining, .. }) = notify::Watcher::update_paths(&mut self.notified, core::mem::take(&mut operations)) {
            let refused = match origin {
                Some(origin) => {
                    operations = remaining;
                    vec![origin]
                }
                None => places.iter().filter(own).filter(|place| !self.refused.contains(*place)).map(watch).collect(),
            };
            for operation in refused.into_iter().filter(|operation| matches!(operation, PathOp::Watch(..)) && !matches!(source.kind, ErrorKind::PathNotFound)) {
                let folder = operation.as_path().to_owned();
                tracing::debug!(error = %source, folder = %folder.display(), "the system refuses to watch this folder, so it is read every second");
                match notify::Watcher::update_paths(&mut self.polled, vec![operation]) {
                    Ok(()) => drop(self.refused.insert(folder)),
                    Err(UpdatePathsError { source, .. }) => tracing::warn!(error = %source, folder = %folder.display(), "edits in this folder stay unseen"),
                }
            }
        }
        self.is_edited |= !places.is_subset(&self.watched);
        self.watched = places;
    }
}
