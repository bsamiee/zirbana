use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use itertools::Itertools;
use serde::Serialize;
use tokio::time::{Instant, timeout};
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CloudInit {
    Absent,
    Disabled { detail: String },
    Complete,
    Degraded { detail: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &mut Machine, within: Duration) -> Result<CloudInit, MachineError> {
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let look = async || {
        let current = if machine.is_disconnected() { machine.reconnect().await? } else { machine.clone() };
        status(&current, left()).await.map(|state| (current, state))
    };
    let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times();
    let (current, state) = look.retry(pauses).when(is_passing).adjust(|_, pause| Some(pause?.min(left())).filter(|left| !left.is_zero())).await?;
    *machine = current;
    Ok(state)
}

fn is_passing(failure: &MachineError) -> bool {
    match failure {
        MachineError::Command { source, .. } => matches!(source.status, ExitStatus::Signalled(_)),
        MachineError::Timeout { .. } => true,
        #[cfg(feature = "ssh")]
        MachineError::Ssh(zirbana_ssh::SshError::Login { partial: false, .. }) => true,
        failure => failure.is_retryable(),
    }
}

async fn status(machine: &Machine, left: Duration) -> Result<CloudInit, MachineError> {
    const ANSWERS_WITHIN: Duration = Duration::from_secs(10);
    const STATUS: &str = r#"
        command -v cloud-init >/dev/null || exit 0
        timeout "$1" cloud-init status --wait >/dev/null 2>&1
        exec cloud-init status --long"#;
    let expired = |stated: &str| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("cloud-init ({stated})") };
    let command = shell(STATUS, [left.as_secs().max(1).to_string()]);
    let looked = timeout(left.saturating_add(ANSWERS_WITHIN), machine.run(command, &[], Privilege::User)).await;
    let output = looked.map_err(|_| expired("the host stopped answering"))??;
    let detail = String::from_utf8_lossy(output.stdout.trim_ascii()).into_owned();
    match (output.status, detail.strip_prefix("status: ").and_then(|stated| stated.lines().next())) {
        (ExitStatus::Exited(0), None) => Ok(CloudInit::Absent),
        (ExitStatus::Exited(0 | 2), Some("disabled")) => Ok(CloudInit::Disabled { detail }),
        (ExitStatus::Exited(0 | 2), Some("not run" | "not started" | "running")) => Err(expired(&detail.lines().format(", ").to_string())),
        (ExitStatus::Exited(0), Some(_)) => Ok(CloudInit::Complete),
        (ExitStatus::Exited(2), Some(_)) => Ok(CloudInit::Degraded { detail }),
        (status, _) => {
            let diagnostic = [detail, String::from_utf8_lossy_owned(output.stderr)].into_iter().filter(|text| !text.is_empty()).join("\n");
            Err(MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: "cloud-init status --long".to_owned(), status, diagnostic } })
        }
    }
}
