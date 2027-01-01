use core::{convert, iter, num::NonZero, time::Duration};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{existing, replace, replacement::Content};
use zirbana_machine::{Machine, MachineError, Privilege};

use super::supervision::{Dispatch, Outcome};
use crate::{Docker, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Stage {
    Absent,
    Ready,
    Withdrawn,
    Started,
    Ended(Outcome<Result<String, String>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub folder: PathBuf,
    pub container: String,
}

impl Run {
    fn outcome(&self) -> PathBuf { self.folder.join("outcome") }
    fn mark(&self, decided: &Stage) -> PathBuf { self.folder.join(<&str>::from(decided)) }

    // --- [CONTROL]

    pub async fn stage(&self, machine: &Machine, privilege: Privilege) -> Result<Stage, MachineError> {
        let (ended, decided) = (self.outcome(), [Stage::Started, Stage::Withdrawn, Stage::Ready].map(|stage| (self.mark(&stage), stage)));
        let files = machine.with_privilege(privilege).contents::<Vec<u8>>(iter::once(&ended).chain(decided.iter().map(|(mark, _)| mark))).await?;
        match files.get(&ended) {
            Some(outcome) => machine.decode("outcome of a container", outcome).map(Stage::Ended),
            None => Ok(decided.into_iter().find_map(|(mark, stage)| files.contains_key(&mark).then_some(stage)).unwrap_or(Stage::Absent)),
        }
    }

    pub async fn prepare(&self, machine: &Machine, privilege: Privilege, dispatch: Dispatch) -> Result<Stage, MachineError> {
        let decided = match dispatch {
            Dispatch::Start => Stage::Ready,
            Dispatch::Retire => Stage::Started,
        };
        match self.stage(machine, privilege).await? {
            Stage::Absent => machine.with_privilege(privilege).place([(self.mark(&decided), Content::file(Vec::new(), 0o600))]).await.map(|_| decided),
            recorded => Ok(recorded),
        }
    }

    pub async fn withdraw(&self, machine: &Machine, privilege: Privilege) -> Result<Stage, MachineError> {
        let moved = machine.with_privilege(privilege).exec([PathBuf::from("mv"), self.mark(&Stage::Ready), self.mark(&Stage::Withdrawn)]).await;
        match self.stage(machine, privilege).await? {
            Stage::Ready => moved.map(|_| Stage::Ready),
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
        let retries = ExponentialBuilder::default().with_jitter();
        let Some(outcome) = (|| self.follow(&lock, docker, limit, each_end)).retry(retries).when(DockerError::is_transient).await? else { return Ok(()) };
        let outcome = Arc::<[u8]>::from(serde_json::to_vec(&outcome)?);
        let save = || {
            let (path, outcome) = (self.outcome(), Arc::clone(&outcome));
            holding(&lock, move |_| replace(&path, Some(0o600), &*outcome))
        };
        Ok(save.retry(retries).await?)
    }

    async fn follow(&self, lock: &Arc<Lock>, docker: &Docker, limit: Option<Duration>, each_end: NonZero<usize>) -> Result<Option<Outcome<Result<String, String>>>, DockerError> {
        let dispatch = match self.stage(&Machine::LOCAL, Privilege::User).await? {
            Stage::Ready => Dispatch::Start,
            Stage::Started => Dispatch::Retire,
            Stage::Absent | Stage::Withdrawn | Stage::Ended(_) => return Ok(None),
        };
        let decide = async || {
            if dispatch == Dispatch::Start {
                let [ready, started] = [Stage::Ready, Stage::Started].map(|stage| self.mark(&stage));
                let starting = holding(lock, move |folder| {
                    existing(fs_err::rename(ready, started))?.ok_or(ErrorKind::Interrupted)?;
                    fs_err::File::open(folder.path())?.sync_all()
                });
                starting.await?;
            }
            Ok::<_, DockerError>(dispatch)
        };
        let outcome = docker.supervise(&self.container, limit, each_end, decide).await?;
        Ok(Some(outcome.map(|output| output.map_err(|unread| Report::new(unread).to_string()), convert::identity)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn holding(lock: &Arc<Lock>, change: impl FnOnce(&Lock) -> io::Result<()> + Send + 'static) -> io::Result<()> {
    let lock = Arc::clone(lock);
    task::spawn_blocking(move || change(&lock)).await?
}
