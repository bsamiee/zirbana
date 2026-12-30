use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::{Content, Entry, Placement};

use crate::collections::grouped;
use crate::errors::{Failure, ServiceError};
use crate::manager::ServiceManager;
use crate::plan::Group;
use crate::service::{FileKind, Readiness, ServiceId};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::supervision::{Scope, ServiceReload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct Invocation {
    is_active: bool,
    since: Option<Timestamp>,
    pid: Option<NonZero<u32>>,
}

impl From<&ServiceStatus> for Invocation {
    fn from(status: &ServiceStatus) -> Self {
        let pid = match status.process {
            ProcessState::Running { pid } if status.since.is_none() => Some(pid),
            ProcessState::Running { .. } | ProcessState::NotLoaded | ProcessState::Ended(_) => None,
        };
        Self { is_active: status.is_active(), since: status.since, pid }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum Stage {
    Preparing,
    Replacing,
    Placed,
    Starting { after: Option<Timestamp>, readiness: Option<Readiness> },
    Reloaded { pid: NonZero<u32>, readiness: Option<Readiness> },
}

impl Stage {
    pub(crate) fn is_reached(&self, status: &ServiceStatus) -> bool {
        match self {
            Self::Preparing | Self::Replacing => false,
            Self::Placed => true,
            Self::Starting { after, .. } => {
                let is_running = status.finished || status.is_active() && status.active != Some(ActiveState::Activating);
                is_running && (status.since.is_none() || status.since != *after)
            }
            Self::Reloaded { pid, .. } => status.process == ProcessState::Running { pid: *pid },
        }
    }

    pub(crate) const fn readiness(&self) -> Option<&Readiness> {
        match self {
            Self::Starting { readiness, .. } | Self::Reloaded { readiness, .. } => readiness.as_ref(),
            Self::Preparing | Self::Replacing | Self::Placed => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Undo<'journal> {
    Keep,
    Reload(&'journal ServiceReload, Duration),
    Start,
    Retire,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Journal {
    pub(crate) id: ServiceId,
    former: Invocation,
    pub(crate) reload: Option<(ServiceReload, Duration)>,
    units: Vec<PathBuf>,
    files: BTreeSet<PathBuf>,
}

impl Journal {
    pub(crate) fn new(manager: &ServiceManager, id: &ServiceId, status: &ServiceStatus, reload: Option<(ServiceReload, Duration)>, files: BTreeSet<PathBuf>) -> Self {
        Self { id: id.clone(), former: status.into(), reload, units: manager.owned_paths(id).into_keys().collect(), files }
    }

    pub(crate) fn undo(&self, stage: &Stage, status: &ServiceStatus) -> Undo<'_> {
        match (self.former == Invocation::from(status), stage, &self.reload) {
            (false, Stage::Preparing, _) if status.is_active() || !self.former.is_active => Undo::Keep,
            (false, ..) if self.former.is_active => Undo::Start,
            (false, ..) => Undo::Retire,
            (true, Stage::Replacing | Stage::Reloaded { .. }, Some((reload, within))) => Undo::Reload(reload, *within),
            (true, Stage::Preparing | Stage::Placed | Stage::Starting { .. }, Some(_)) | (true, _, None) => Undo::Keep,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

impl ServiceManager {
    pub(crate) fn recorded(&self, journal: &Journal) -> Result<Vec<Placement>, ServiceError> {
        let content = serde_json::to_vec(journal).map_err(io::Error::from)?;
        let backup = [(self.backup_path(&journal.id), Content::Absent), (self.journal_path(&journal.id), Content::file(content, 0o600))];
        let copies = iter::chain(self.unit_copies(journal), self.file_copies(journal)).map(|(path, copy)| (copy, Content::Copy(path.clone())));
        Ok(backup.into_iter().chain(copies).map(Placement::from).chain([self.reached(&journal.id, &Stage::Preparing)?]).collect())
    }

    pub(crate) fn reached(&self, id: &ServiceId, stage: &Stage) -> Result<Placement, ServiceError> {
        Ok(Placement { path: self.stage_path(id), content: Content::file(serde_json::to_vec(stage).map_err(io::Error::from)?, 0o600) })
    }

    pub(crate) async fn restore(&self, scope: Scope, journals: &[&Journal]) -> Result<(), ServiceError> {
        let replacing = journals.iter().map(|journal| self.reached(&journal.id, &Stage::Replacing)).collect::<Result<Vec<_>, _>>()?;
        let units = journals.iter().flat_map(|journal| self.unit_copies(journal)).map(|(path, copy)| Placement { path: path.clone(), content: Content::Copy(copy) });
        let records = journals.iter().filter(|journal| !journal.files.is_empty()).filter_map(|journal| {
            let record = self.record_path(&journal.id);
            Some((journal.id.clone(), self.unit_copies(journal).find(|(path, _)| **path == record)?.1))
        });
        let files = journals.iter().flat_map(|journal| self.file_copies(journal).map(move |(path, copy)| (&journal.id, path, copy)));
        self.restore_files(scope, replacing.into_iter().chain(units).collect(), records.collect(), files.collect()).await
    }

    pub(crate) async fn forget(&self, ids: impl IntoIterator<Item = &ServiceId>) -> Vec<Failure> {
        let scopes = grouped::<_, _, Vec<_>>(ids.into_iter().map(|id| (id.scope, [id])));
        let forgetting = scopes.into_iter().map(async |(scope, ids)| {
            let paths = ids.iter().flat_map(|id| [self.staged_program(id), self.backup_path(id), self.stage_path(id)]);
            let removed = self.write(scope, paths.map(|path| Placement { path, content: Content::Absent }).collect()).await;
            removed.err().map(|error| Failure::new(ids, error))
        });
        join_all(forgetting).await.into_iter().flatten().collect()
    }

    // --- [PATHS]

    pub(crate) fn staged_program(&self, id: &ServiceId) -> PathBuf { self.program_directory(id).with_file_name(format!(".{}", id.name)) }

    pub(crate) fn stage_path(&self, id: &ServiceId) -> PathBuf { self.state_path(id, "journal") }

    fn backup_path(&self, id: &ServiceId) -> PathBuf { self.state_path(id, "backup") }

    fn journal_path(&self, id: &ServiceId) -> PathBuf { self.backup_path(id).join("journal") }

    fn unit_copies<'journal>(&self, Journal { id, units, .. }: &'journal Journal) -> impl Iterator<Item = (&'journal PathBuf, PathBuf)> {
        let backup = self.backup_path(id);
        units.iter().enumerate().map(move |(index, path)| (path, backup.join(index.to_string())))
    }

    fn file_copies<'journal>(&self, Journal { id, units, files, .. }: &'journal Journal) -> impl Iterator<Item = (&'journal PathBuf, PathBuf)> {
        let backup = self.backup_path(id);
        iter::zip(files, units.len()..).map(move |(path, index)| (path, backup.join(index.to_string())))
    }
}

// --- [READING]

impl ServiceManager {
    pub(crate) fn stage(&self, id: &ServiceId, bytes: &[u8]) -> Result<Stage, ServiceError> { self.decode(&self.stage_path(id), bytes) }

    pub(crate) async fn journal(&self, id: &ServiceId) -> Result<Option<Journal>, ServiceError> {
        let path = self.journal_path(id);
        let journal = self.machine.with_privilege(id.scope.into()).read(&path).await?;
        journal.map(|bytes| self.decode(&path, &bytes)).transpose()
    }

    fn decode<T: DeserializeOwned>(&self, path: &Path, bytes: &[u8]) -> Result<T, ServiceError> { Ok(self.machine.decode(&format!("journal at `{}`", path.display()), bytes)?) }
}

impl Group<'_> {
    pub(crate) async fn stages(&self, scopes: &BTreeSet<Scope>) -> Result<BTreeMap<ServiceId, Vec<u8>>, ServiceError> {
        let Self { manager, prefix, .. } = *self;
        let reading = scopes.iter().map(async |&scope| manager.machine.with_privilege(scope.into()).read_folders([manager.folders(scope).state.as_path()], prefix).await);
        let stage = |(path, entry): (PathBuf, Entry)| match (self.identify(&path)?, entry) {
            ((id, FileKind::Journal), Entry::File(bytes)) => Some((id, bytes)),
            _ => None,
        };
        let stages = join_all(reading).await.into_iter().flatten_ok().process_results(|files| files.filter_map(stage).collect::<BTreeMap<_, _>>())?;
        let names = self.selected(stages.keys()).into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
        Ok(stages.into_iter().filter(|(id, _)| names.contains(&id.name)).collect())
    }
}
