use core::time::Duration;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::shell;
use crate::errors::MachineError;
use crate::machine::{Machine, poll};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudInit {
    Absent,
    Disabled { detail: String },
    Complete,
    Degraded { detail: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    #[serde(rename = "not started", alias = "not run")]
    NotStarted,
    Running,
    Done,
    Error,
    Disabled,
}

#[derive(Deserialize)]
struct Report {
    status: Stage,
    detail: String,
    errors: Vec<String>,
    #[serde(default)]
    recoverable_errors: BTreeMap<String, Vec<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &mut Machine, within: Duration) -> Result<CloudInit, MachineError> {
    let (host, deadline) = (machine.host().into_owned(), Instant::now() + within);
    let connection = Mutex::new(machine);
    poll(host, "cloud-init", within, || attempt(&connection, deadline), is_pending).await
}

async fn attempt(connection: &Mutex<&mut Machine>, deadline: Instant) -> Result<CloudInit, MachineError> {
    let mut machine = connection.lock().await;
    **machine = machine.current().await?;
    status(&machine, deadline.saturating_duration_since(Instant::now())).await
}

fn is_pending(failure: &MachineError) -> bool {
    match failure {
        MachineError::Timeout { .. } => true,
        MachineError::Command { source, .. } => matches!(source.status, ExitStatus::Signalled(_)),
        #[cfg(feature = "ssh")]
        MachineError::Ssh(failure) => failure.is_login_refused() || failure.is_retryable(),
        MachineError::Malformed { .. } | MachineError::Failed { .. } | MachineError::Io(_) => false,
    }
}

async fn status(machine: &Machine, left: Duration) -> Result<CloudInit, MachineError> {
    const ABSENT: ExitStatus = ExitStatus::Exited(66);
    const STATUS: &str = r#"
        command -v cloud-init >/dev/null || exit 66
        timeout "$1" cloud-init status --wait >/dev/null 2>&1
        exec cloud-init status --format=json"#;
    let failed = |status, diagnostic| MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: "cloud-init status".to_owned(), status, diagnostic } };
    let output = machine.run(shell(STATUS).args([left.as_secs().max(1).to_string()])).await?;
    let status = match output.status {
        ABSENT => return Ok(CloudInit::Absent),
        status @ ExitStatus::Exited(0..=2) if !output.stdout.trim_ascii().is_empty() => status,
        status => return Err(failed(status, String::from_utf8_lossy(&output.stderr).into_owned())),
    };
    let Report { status: stage, detail, errors, recoverable_errors } = machine.decode("cloud-init status", &output.stdout)?;
    let warnings = recoverable_errors.iter().flat_map(|(level, messages)| messages.iter().map(move |message| format!("{level}: {message}"))).join("\n");
    match stage {
        Stage::NotStarted | Stage::Running => Err(MachineError::Timeout { host: machine.host().into_owned(), operation: "its first boot".to_owned() }),
        Stage::Disabled => Ok(CloudInit::Disabled { detail }),
        Stage::Error => Err(failed(status, match errors.as_slice() {
            [] => detail,
            errors => errors.join("\n"),
        })),
        Stage::Done if warnings.is_empty() => Ok(CloudInit::Complete),
        Stage::Done => Ok(CloudInit::Degraded { detail: warnings }),
    }
}
