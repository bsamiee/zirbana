use core::time::Duration;
use std::collections::BTreeMap;

use backon::{BackoffBuilder, ExponentialBuilder, RetryableWithContext};
use itertools::Itertools;
use serde::Deserialize;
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
    let started = Instant::now();
    let remaining = || within.saturating_sub(started.elapsed());
    let observe = async |mut connection: Machine| {
        let state = async {
            if connection.is_disconnected() {
                connection = connection.reconnect().await?;
            }
            status(&connection, remaining()).await
        };
        let state = state.await;
        (connection, state)
    };
    let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times().build();
    let pauses = pauses.map(|pause| pause.min(remaining())).take_while(|pause| !pause.is_zero());
    let (connection, state) = observe.retry(pauses).context(machine.clone()).when(should_retry).await;
    *machine = connection;
    state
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
    const ABSENT: ExitStatus = ExitStatus::Exited(66);
    const STATUS: &str = r#"
        command -v cloud-init >/dev/null || exit 66
        timeout "$1" cloud-init status --wait >/dev/null 2>&1
        exec cloud-init status --format=json"#;
    let expired = |stage: &str| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("cloud-init ({stage})") };
    let failed = |status, diagnostic| MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: "cloud-init status".to_owned(), status, diagnostic } };
    let command = shell(STATUS, [left.as_secs().max(1).to_string()]);
    let output = timeout(left.saturating_add(ANSWERS_WITHIN), machine.run(command, &[], Privilege::User)).await.map_err(|_| expired("the host stopped answering"))??;
    let status = match output.status {
        ABSENT => return Ok(CloudInit::Absent),
        status @ ExitStatus::Exited(0..=2) => status,
        status => return Err(failed(status, String::from_utf8_lossy(&output.stderr).into_owned())),
    };
    let Report { status: stage, detail, errors, recoverable_errors } = machine.decode("cloud-init status", &output.stdout)?;
    let warnings = recoverable_errors.iter().flat_map(|(level, messages)| messages.iter().map(move |message| format!("{level}: {message}"))).join("\n");
    match stage {
        Stage::NotStarted | Stage::Running => Err(expired("its first boot is unfinished")),
        Stage::Disabled => Ok(CloudInit::Disabled { detail }),
        Stage::Error => Err(failed(status, match errors.as_slice() {
            [] => detail,
            errors => errors.join("\n"),
        })),
        Stage::Done if warnings.is_empty() => Ok(CloudInit::Complete),
        Stage::Done => Ok(CloudInit::Degraded { detail: warnings }),
    }
}
