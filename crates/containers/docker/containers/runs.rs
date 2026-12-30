use core::{num::NonZero, time::Duration};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use tokio::task;
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{existing, replace, replacement::Content};
use zirbana_machine::{Machine, MachineError, Privilege};

use super::supervision::{Dispatch, Outcome};
use crate::{Docker, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Absent,
    Ready,
    Withdrawn,
    Started,
    Ended(Outcome<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, VariantArray)]
#[display(rename_all = "lowercase")]
enum Mark {
    Outcome,
    Started,
    Withdrawn,
    Ready,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    container: String,
    outcome: Outcome<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub folder: PathBuf,
    pub container: String,
}

impl Run {
    fn path(&self, mark: Mark) -> PathBuf { self.folder.join(mark.to_string()) }

    // --- [CONTROL]

    pub async fn stage(&self, machine: &Machine, privilege: Privilege) -> Result<Stage, MachineError> {
        let marks = Mark::VARIANTS.iter().map(|mark| (*mark, self.path(*mark))).collect::<Vec<_>>();
        let mut files = machine.with_privilege(privilege).contents::<Vec<u8>>(marks.iter().map(|(_, path)| path.as_path())).await?;
        let Some((mark, contents)) = marks.into_iter().find_map(|(mark, path)| Some((mark, files.remove(&path)?))) else { return Ok(Stage::Absent) };
        let (container, stage) = match mark {
            Mark::Outcome => {
                let Receipt { container, outcome } = machine.decode("outcome of a container", &contents)?;
                (container.into_bytes(), Stage::Ended(outcome))
            }
            Mark::Started => (contents, Stage::Started),
            Mark::Withdrawn => (contents, Stage::Withdrawn),
            Mark::Ready => (contents, Stage::Ready),
        };
        (container == self.container.as_bytes()).then_some(stage).ok_or_else(|| {
            let owner = String::from_utf8_lossy(&container);
            let foreign = format!("`{}` keeps the run of container `{owner}`, expected `{}`", self.folder.display(), self.container);
            io::Error::new(ErrorKind::InvalidData, foreign).into()
        })
    }

    pub async fn prepare(&self, machine: &Machine, privilege: Privilege, dispatch: Dispatch) -> Result<Stage, MachineError> {
        let (mark, stage) = match dispatch {
            Dispatch::Start => (Mark::Ready, Stage::Ready),
            Dispatch::Retire => (Mark::Started, Stage::Started),
        };
        match self.stage(machine, privilege).await? {
            Stage::Absent => machine.with_privilege(privilege).place([(self.path(mark), Content::file(self.container.as_bytes(), 0o600))]).await.map(|_| stage),
            recorded => Ok(recorded),
        }
    }

    pub async fn withdraw(&self, machine: &Machine, privilege: Privilege) -> Result<Stage, MachineError> {
        match self.stage(machine, privilege).await? {
            Stage::Ready => {
                let moved = machine.with_privilege(privilege).exec([PathBuf::from("mv"), self.path(Mark::Ready), self.path(Mark::Withdrawn)]).await;
                match self.stage(machine, privilege).await? {
                    stage @ (Stage::Absent | Stage::Ready) => moved.map(|_| stage),
                    decided => Ok(decided),
                }
            }
            decided => Ok(decided),
        }
    }

    pub async fn remove(&self, machine: &Machine, privilege: Privilege) -> Result<(), MachineError> {
        let _supervisor = if machine.is_local() { existing(LockFile::existing(&self.folder).lock_async(Access::Exclusive).await)? } else { None };
        machine.with_privilege(privilege).place([(self.folder.as_path(), Content::Absent)]).await.map(drop)
    }

    // --- [SUPERVISION]

    pub async fn is_supervised(&self) -> io::Result<bool> {
        let folder = LockFile::existing(&self.folder);
        task::spawn_blocking(move || folder.is_locked()).await?
    }

    pub async fn supervise(&self, docker: &Docker, limit: Option<Duration>, each_end: NonZero<usize>) -> Result<(), DockerError> {
        let Some(lock) = existing(LockFile::existing(&self.folder).try_lock(Access::Exclusive))?.flatten().map(Arc::new) else { return Ok(()) };
        let retries = || ExponentialBuilder::default().with_jitter();
        let is_awaited = |failure: &DockerError| failure.is_transient() || matches!(failure, DockerError::Missing { .. });
        let Some(outcome) = (|| self.follow(&lock, docker, limit, each_end)).retry(retries()).when(is_awaited).await? else { return Ok(()) };
        let receipt = Arc::<[u8]>::from(serde_json::to_vec(&Receipt { container: self.container.clone(), outcome })?);
        let save = || {
            let (lock, path, receipt) = (Arc::clone(&lock), self.path(Mark::Outcome), Arc::clone(&receipt));
            async move {
                let saving = task::spawn_blocking(move || {
                    let _lock = lock;
                    replace(&path, Some(0o600), &*receipt)
                });
                saving.await?
            }
        };
        Ok(save.retry(retries()).await?)
    }

    async fn follow(&self, lock: &Arc<Lock>, docker: &Docker, limit: Option<Duration>, each_end: NonZero<usize>) -> Result<Option<Outcome<String>>, DockerError> {
        let dispatch = match self.stage(&Machine::LOCAL, Privilege::User).await.map_err(io::Error::other)? {
            Stage::Ready => Dispatch::Start,
            Stage::Started => Dispatch::Retire,
            Stage::Absent | Stage::Withdrawn | Stage::Ended(_) => return Ok(None),
        };
        let decide = async || match dispatch {
            Dispatch::Retire => Ok(dispatch),
            Dispatch::Start => {
                let (lock, [ready, started]) = (Arc::clone(lock), [Mark::Ready, Mark::Started].map(|mark| self.path(mark)));
                let starting = task::spawn_blocking(move || {
                    existing(fs_err::rename(ready, started))?.ok_or(ErrorKind::Interrupted)?;
                    fs_err::File::open(lock.path())?.sync_all()
                });
                starting.await.map_err(io::Error::from).flatten()?;
                Ok::<_, DockerError>(dispatch)
            }
        };
        let outcome = docker.supervise(&self.container, limit, each_end, decide).await?;
        Ok(Some(outcome.map_output(|unread| Report::new(unread).to_string())))
    }
}
