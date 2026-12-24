use core::time::Duration;

use backon::{ExponentialBuilder, RetryableWithContext};
use serde::Serialize;
use tokio::time::timeout;
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CloudInit {
    Absent,
    Complete,
    Degraded { detail: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &mut Machine, within: Duration) -> Result<CloudInit, MachineError> {
    let host = machine.host().into_owned();
    let max_delay = Duration::from_secs(30).min(within / 4);
    let waiting = async {
        match status(machine).await {
            Err(source) if source.is_retryable() =>
                reconnect.retry(ExponentialBuilder::default().with_jitter().with_max_delay(max_delay).without_max_times()).when(MachineError::is_retryable).context(machine).await.1,
            settled => settled,
        }
    };
    timeout(within, waiting).await.map_err(|_| MachineError::Timeout { host, operation: "cloud-init readiness".to_owned() })?
}

async fn reconnect(machine: &mut Machine) -> (&mut Machine, Result<CloudInit, MachineError>) {
    let settled = match machine.reconnect().await {
        Ok(renewed) => {
            *machine = renewed;
            status(machine).await
        }
        Err(source) => Err(source),
    };
    (machine, settled)
}

async fn status(machine: &Machine) -> Result<CloudInit, MachineError> {
    const WAIT: &str = r#"
        export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        command -v cloud-init >/dev/null 2>&1 || exit 127
        exec cloud-init status --wait --long
    "#;
    let response = machine.run(["sh", "-c", WAIT], &[], Privilege::User).await?;
    match response.status {
        ExitStatus::Exited(0) => Ok(CloudInit::Complete),
        ExitStatus::Exited(2) => Ok(CloudInit::Degraded { detail: combined(response.stdout, &response.stderr) }),
        ExitStatus::Exited(127) if response.stderr.is_empty() && response.stdout.is_empty() => Ok(CloudInit::Absent),
        status => {
            let source = CommandError { command: "cloud-init status --wait --long".to_owned(), status, stderr: combined(response.stdout, &response.stderr) };
            Err(MachineError::Command { host: machine.host().into_owned(), source })
        }
    }
}

fn combined(mut stdout: Vec<u8>, stderr: &[u8]) -> String {
    if !stdout.is_empty() && !stdout.ends_with(b"\n") && !stderr.is_empty() {
        stdout.push(b'\n');
    }
    stdout.extend_from_slice(stderr);
    String::from_utf8_lossy_owned(stdout)
}
