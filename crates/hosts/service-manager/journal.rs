use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::FutureExt;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Entry, Placement, Source};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::plan::{Exchange, Group, Process, Program, Transition};
use crate::service::{FileKind, ServiceId};
use crate::status::{ActiveState, ServiceStatus};
use crate::supervision::Scope;
use crate::supervisor::Ending;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Invocation {
    pub(crate) is_active: bool,
    since: Option<Timestamp>,
    pid: Option<NonZero<u32>>,
}

impl From<&ServiceStatus> for Invocation {
    fn from(status: &ServiceStatus) -> Self { Self { is_active: status.is_active(), since: status.since, pid: status.process.pid().filter(|_| status.since.is_none()) } }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub(crate) enum Stage {
    Preparing,
    Replacing,
    Placed { after: Option<Invocation> },
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Journal {
    stage: Stage,
    former: Invocation,
    pub(crate) transition: Transition,
    files: BTreeSet<PathBuf>,
}

impl Journal {
    pub(crate) fn is_reached(&self, status: &ServiceStatus) -> bool {
        let invocation = Invocation::from(status);
        match (&self.stage, &self.transition.process) {
            (Stage::Preparing | Stage::Replacing, _) => false,
            (Stage::Placed { .. }, Process::Keep) => true,
            (Stage::Placed { .. }, Process::Reload { .. }) => invocation == self.former,
            (Stage::Placed { after }, Process::Start | Process::Restart) => {
                let is_running = status.finished || status.is_active() && status.active != Some(ActiveState::Activating);
                is_running && *after != Some(invocation)
            }
        }
    }

    fn undo(&self, status: Option<&ServiceStatus>) -> Transition {
        let Some(status) = status else { return Process::Keep.into() };
        match (self.former == Invocation::from(status), &self.stage, &self.transition.process) {
            (false, Stage::Preparing, _) if status.is_active() || !self.former.is_active => Process::Keep.into(),
            (false, ..) if self.former.is_active => Transition { ending: Some(Ending::Stop), process: Process::Start, .. },
            (false, ..) => Transition { ending: Some(Ending::Retire), process: Process::Keep, .. },
            (true, Stage::Replacing | Stage::Placed { .. }, reload @ Process::Reload { .. }) => reload.clone().into(),
            (true, Stage::Preparing, _) | (true, _, Process::Keep | Process::Start | Process::Restart) => Process::Keep.into(),
        }
    }
}

pub(crate) struct Attempt {
    pub(crate) id: ServiceId,
    pub(crate) former: Invocation,
    pub(crate) transition: Transition,
    pub(crate) own: Vec<Placement>,
    pub(crate) files: BTreeMap<PathBuf, Content>,
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) service: ServiceId,
    pub(crate) error: ServiceError,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ATTEMPTS]

impl ServiceManager {
    pub(crate) fn attempt(&self, id: &ServiceId, status: &ServiceStatus, transition: Transition, Exchange { units, program, files, .. }: &Exchange) -> Attempt {
        let upload = match program {
            Program::Upload { source, destination } => Some((destination.clone(), Content::File { source: Source::File(source.clone()), mode: 0o755, .. })),
            Program::Keep | Program::Remove => None,
        };
        let replaced = self.owned_paths(id).into_iter().filter(|(_, kind)| *kind != FileKind::Programs || *program != Program::Keep).map(|(path, kind)| {
            let content = match (units.get(&path), kind) {
                (Some(Entry::Link(target)), _) => Content::Link(target.clone()),
                (Some(Entry::File(bytes)), FileKind::Plist | FileKind::Env | FileKind::Record) => Content::file(bytes.clone(), 0o600),
                (Some(Entry::File(bytes)), _) => Content::file(bytes.clone(), 0o644),
                (None, _) => Content::Absent,
            };
            (path, content)
        });
        let own = replaced.chain(upload).map(Placement::from).collect();
        let files = files.iter().map(|(path, change)| (path.clone(), change.file.as_ref().map_or(Content::Absent, Content::from))).collect();
        Attempt { id: id.clone(), former: status.into(), transition, own, files }
    }

    pub(crate) fn reversal(&self, id: ServiceId, journal: Journal, status: Option<&ServiceStatus>) -> Attempt {
        let transition = journal.undo(status);
        let (own, files) = match journal.stage {
            Stage::Preparing => (BTreeMap::new(), BTreeSet::new()),
            Stage::Replacing | Stage::Placed { .. } => (self.owned_paths(&id), journal.files),
        };
        let copied = |path: PathBuf| {
            let copy = self.copy_path(&id, &path);
            (path, Content::Copy(copy))
        };
        let (own, files) = (own.into_keys().map(copied).map(Placement::from).collect(), files.into_iter().map(copied).collect());
        Attempt { id, former: journal.former, transition, own, files }
    }
}

// --- [WRITING]

impl ServiceManager {
    pub(crate) async fn record(&self, scope: Scope, attempts: &[Attempt]) -> Result<(), ServiceError> {
        let placements = attempts.iter().map(|attempt| {
            let Attempt { id, files, .. } = attempt;
            let copied = self.owned_paths(id).into_keys().chain(files.keys().cloned()).map(|path| (self.copy_path(id, &path), Content::Copy(path)));
            let backup = iter::once((self.backup_path(id), Content::Absent)).chain(copied).map(Placement::from);
            Ok::<_, ServiceError>(backup.chain([self.journaled(attempt, Stage::Preparing)?]).collect::<Vec<_>>())
        });
        let placements = placements.flatten_ok().collect::<Result<_, _>>()?;
        let locks = attempts.iter().find(|attempt| !attempt.files.is_empty()).map_or_default(|_| self.record_locks(scope));
        self.while_locked(locks, self.write(scope, placements).boxed_local()).await
    }

    pub(crate) fn journaled(&self, Attempt { id, former, transition, files, .. }: &Attempt, stage: Stage) -> Result<Placement, ServiceError> {
        let journal = Journal { stage, former: *former, transition: transition.clone(), files: files.keys().cloned().collect() };
        Ok(Placement { path: self.journal_path(id), content: Content::file(serde_json::to_vec(&journal).map_err(io::Error::from)?, 0o600) })
    }

    pub(crate) async fn forget(&self, ids: impl IntoIterator<Item = &ServiceId>) -> Vec<Failure> {
        let scopes = grouped::<_, _, Vec<_>>(ids.into_iter().map(|id| (id.scope, [id])));
        let forgetting = scopes.into_iter().map(async |(scope, ids)| {
            let paths = ids.iter().flat_map(|id| [self.journal_path(id), self.backup_path(id)]);
            let forgotten = self.write(scope, paths.map(|path| Placement { path, content: Content::Absent }).collect()).await;
            iter::zip(ids, forgotten.err()).map(|(id, error)| Failure { service: id.clone(), error })
        });
        join_all(forgetting).await.into_iter().flatten().collect()
    }

    // --- [PATHS]

    pub(crate) fn journal_path(&self, id: &ServiceId) -> PathBuf { self.state_path(id, "journal") }

    fn backup_path(&self, id: &ServiceId) -> PathBuf { self.state_path(id, "backup") }

    fn copy_path(&self, id: &ServiceId, path: &Path) -> PathBuf {
        let digest = Sha256::digest(path.as_os_str().as_bytes()).0;
        self.backup_path(id).join(digest.map(|byte| format!("{byte:02x}")).concat())
    }
}

// --- [READING]

impl Group<'_> {
    pub(crate) async fn journals(&self, scopes: &BTreeSet<Scope>) -> Result<BTreeMap<ServiceId, Result<Journal, ServiceError>>, ServiceError> {
        let Self { manager, prefix, .. } = *self;
        let reading = scopes.iter().map(async |&scope| manager.machine.with_privilege(scope.into()).read_folders([manager.folders(scope).state.as_path()], prefix).await);
        let journal = |(path, entry): (PathBuf, Entry)| {
            let (id, _) = self.identify(&path).filter(|(_, kind)| *kind == FileKind::Journal)?;
            let Entry::File(bytes) = entry else { return None };
            Some((id, manager.machine.decode(&format!("journal at `{}`", path.display()), &bytes).map_err(ServiceError::from)))
        };
        let journals = join_all(reading).await.into_iter().flatten_ok().process_results(|files| files.filter_map(journal).collect::<BTreeMap<_, _>>())?;
        let names = self.selected(journals.keys()).into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
        Ok(journals.into_iter().filter(|(id, _)| names.contains(&id.name)).collect())
    }
}
