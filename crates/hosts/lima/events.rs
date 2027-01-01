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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Requirement {
    pub step: u32,
    pub total: u32,
    pub description: String,
    #[serde(flatten)]
    pub state: RequirementState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(from = "Outcome")]
pub enum RequirementState {
    Pending,
    Done,
    Failed,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Outcome {
    done: bool,
    failed: bool,
}

impl From<Outcome> for RequirementState {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome { failed: true, .. } => Self::Failed,
            Outcome { done: true, .. } => Self::Done,
            Outcome { .. } => Self::Pending,
        }
    }
}

// --- [STATUS]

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
            let Ok(events) = Process::<io::Error>::spawn(self.command(&["watch", "--json", name])) else { return pending().await };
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
    let Some(mut file) = existing(fs_err::tokio::File::open(log).await)? else { return Ok(None) };
    let length = file.metadata().await?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(1 << 16))).await?;
    let mut end = Vec::new();
    file.read_to_end(&mut end).await?;
    let line = end.trim_ascii_end().rsplit(|&byte| byte == b'\n').next();
    Ok(line.and_then(|line| decode(line).ok()).map(|event: Event| event.status))
}
