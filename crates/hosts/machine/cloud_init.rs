use core::iter;
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use serde::Serialize;
use tokio::time::{sleep, timeout};
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::{Privilege, shell};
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
    let expired = MachineError::Timeout { host: machine.host().into_owned(), operation: "cloud-init readiness".to_owned() };
    let delays = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(30).min(within / 4)).without_max_times().build();
    let waiting = async {
        for delay in iter::once(Duration::ZERO).chain(delays) {
            sleep(delay).await;
            match status(machine).await {
                Err(source) if source.is_retryable() => (),
                settled => return Some(settled),
            }
            match machine.reconnect().await {
                Ok(renewed) => *machine = renewed,
                Err(source) if source.is_retryable() => (),
                Err(source) => return Some(Err(source)),
            }
        }
        None
    };
    timeout(within, waiting).await.ok().flatten().unwrap_or(Err(expired))
}

async fn status(machine: &Machine) -> Result<CloudInit, MachineError> {
    const WAIT: &str = "command -v cloud-init >/dev/null 2>&1 || exit 127; exec cloud-init status --wait --long 2>&1";
    let response = machine.run(shell(WAIT, [""; 0]), &[], Privilege::User).await?;
    let detail = String::from_utf8_lossy_owned(response.stdout);
    match response.status {
        ExitStatus::Exited(0) => Ok(CloudInit::Complete),
        ExitStatus::Exited(2) => Ok(CloudInit::Degraded { detail }),
        ExitStatus::Exited(127) if detail.is_empty() => Ok(CloudInit::Absent),
        status => Err(MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: "cloud-init status --wait --long".to_owned(), status, diagnostic: detail } }),
    }
}
