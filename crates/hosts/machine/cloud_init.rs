use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use tokio::time::{Instant, timeout};
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::{Privilege, shell};
use crate::{errors::MachineError, machine::Machine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudInit {
    Absent,
    Disabled { detail: String },
    Complete,
    Degraded { detail: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &mut Machine, within: Duration) -> Result<CloudInit, MachineError> {
    let started = Instant::now();
    let remaining = || within.saturating_sub(started.elapsed());
    let observe = async || {
        let current = if machine.is_disconnected() { machine.reconnect().await? } else { machine.clone() };
        status(&current, remaining()).await.map(|state| (current, state))
    };
    let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times();
    let (current, state) = observe.retry(pauses).when(should_retry).adjust(|_, pause| pause.filter(|&pause| pause < remaining())).await?;
    *machine = current;
    Ok(state)
}

fn should_retry(failure: &MachineError) -> bool {
    match failure {
        MachineError::Timeout { .. } => true,
        MachineError::Command { source, .. } => matches!(source.status, ExitStatus::Signalled(_)),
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
        exec cloud-init status --long 2>&1"#;
    let expired = |stage: &str| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("cloud-init ({stage})") };
    let command = shell(STATUS, [left.as_secs().max(1).to_string()]);
    let output = timeout(left.saturating_add(ANSWERS_WITHIN), machine.run(command, &[], Privilege::User)).await.map_err(|_| expired("the host stopped answering"))??;
    let detail = String::from_utf8_lossy(output.stdout.trim_ascii()).into_owned();
    match (output.status, detail.lines().find_map(|line| line.strip_prefix("status: "))) {
        (ExitStatus::Exited(0), None) => Ok(CloudInit::Absent),
        (ExitStatus::Exited(0 | 2), Some("disabled")) => Ok(CloudInit::Disabled { detail }),
        (ExitStatus::Exited(0 | 2), Some("not run" | "not started" | "running")) => Err(expired(&detail)),
        (ExitStatus::Exited(0), Some(_)) => Ok(CloudInit::Complete),
        (ExitStatus::Exited(2), Some(_)) => Ok(CloudInit::Degraded { detail }),
        (status, _) => Err(MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: "cloud-init status --long".to_owned(), status, diagnostic: detail } }),
    }
}
