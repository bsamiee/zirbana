use core::future::pending;
use std::io::{self, SeekFrom};
use std::path::Path;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};
use tokio::process::Command;
use zirbana_filesystem::existing;
use zirbana_terminal::process::Process;

use crate::limactl::{Lima, LimaError, decode};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUIREMENTS]

#[derive(Deserialize)]
struct ReportedRequirement {
    step: u32,
    total: u32,
    description: String,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementState {
    Pending,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "ReportedRequirement")]
pub struct Requirement {
    pub step: u32,
    pub total: u32,
    pub description: String,
    pub state: RequirementState,
}

impl From<ReportedRequirement> for Requirement {
    fn from(ReportedRequirement { step, total, description, done, failed }: ReportedRequirement) -> Self {
        let state = match (failed, done) {
            (true, _) => RequirementState::Failed,
            (false, true) => RequirementState::Done,
            (false, false) => RequirementState::Pending,
        };
        Self { step, total, description, state }
    }
}

// --- [EVENTS]

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct AgentStatus {
    pub(crate) running: bool,
    pub(crate) degraded: bool,
    pub(crate) errors: Vec<String>,
    requirement_progress: Option<Requirement>,
}

#[derive(Deserialize)]
struct Event {
    status: AgentStatus,
}

#[derive(Deserialize)]
struct WatchedEvent {
    event: Event,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lima {
    pub(crate) async fn follow(&self, name: &str, command: Command, mut progress: impl FnMut(Requirement)) -> Result<(), LimaError> {
        let watching = async {
            let Ok(events) = Process::spawn(&mut self.command(&["watch", "--json", name])) else { return pending().await };
            let mut lines = BufReader::new(events).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                decode(line.as_bytes()).ok().and_then(|watched: WatchedEvent| watched.event.status.requirement_progress).into_iter().for_each(&mut progress);
            }
            pending().await
        };
        tokio::select! {
            biased;
            started = self.complete(command, &[]) => started.map(drop),
            unwatched = watching => unwatched,
        }
    }
}

pub(crate) async fn latest(log: &Path) -> io::Result<Option<AgentStatus>> {
    let end = existing(end_of(log).await)?.unwrap_or_default();
    let line = end.trim_ascii_end().rsplit(|&byte| byte == b'\n').next();
    Ok(line.and_then(|line| decode(line).ok()).map(|event: Event| event.status))
}

async fn end_of(log: &Path) -> io::Result<Vec<u8>> {
    let mut file = fs_err::tokio::File::open(log).await?;
    let length = file.metadata().await?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(1 << 16))).await?;
    let mut end = Vec::new();
    file.read_to_end(&mut end).await?;
    Ok(end)
}
