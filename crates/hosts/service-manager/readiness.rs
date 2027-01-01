use core::{future::pending, net::SocketAddr, pin::pin, time::Duration};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{self, Either};
use nonempty_collections::NEVec;
use tokio::time::{self, Instant};
use zirbana_machine::{Machine, MachineError};

use crate::checks::CheckError;
use crate::errors::ServiceError;
use crate::service::{Readiness, ServiceId};
use crate::supervision::{Check, Scope};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Readiness {
    pub async fn wait(&self, machine: &Machine, id: &ServiceId) -> Result<(), ServiceError> {
        let ended = async { if machine.is_local() { wait_for_main_process_exit().await } else { pending().await } };
        self.wait_or_exit(ended, machine, id).await
    }

    pub(crate) async fn wait_or_exit(&self, ended: impl Future<Output = ()>, machine: &Machine, id: &ServiceId) -> Result<(), ServiceError> {
        const SHORTEST: Duration = Duration::from_millis(10);
        let Self::Check { check, within, .. } = self else { return Ok(()) };
        let asked = async {
            let (deadline, mut last) = (Instant::now() + *within, CheckError::Stalled);
            let asking = async {
                let mut pauses = ExponentialBuilder::default().with_min_delay(SHORTEST).with_max_delay(Duration::from_secs(1)).without_max_times().build();
                loop {
                    let until = if matches!(check, Check::Command(_)) { deadline } else { Instant::now() + probe_timeout(*within) };
                    match ask(machine, id.scope, check, until).await {
                        Err(CheckError::Stalled) if last.is_answer() || matches!(last, CheckError::Reach(MachineError::Command { .. })) => (),
                        Err(error) if !error.is_final(machine) => last = error,
                        outcome => break outcome,
                    }
                    let left = deadline.saturating_duration_since(Instant::now());
                    time::sleep(pauses.next().unwrap_or_default().min(left / 2).max(SHORTEST)).await;
                }
            };
            time::timeout_at(deadline, asking).await.unwrap_or(Err(last))
        };
        let outcome = match future::select(pin!(ended), pin!(asked)).await {
            Either::Left(_) => Err(CheckError::ProcessEnded),
            Either::Right((outcome, _)) => outcome,
        };
        outcome.map_err(not_ready(id, check, *within))
    }

    pub(crate) async fn is_ready(&self, machine: &Machine, id: &ServiceId) -> Result<bool, ServiceError> {
        let asked = match self {
            Self::Check { check: check @ Check::Command(_), within, .. } => Ok(ask(machine, id.scope, check, Instant::now() + *within).await.map_err(not_ready(id, check, *within))),
            Self::Notify { within } | Self::Check { within, .. } => time::timeout(probe_timeout(*within), self.wait_or_exit(pending(), machine, id)).await,
        };
        match asked {
            Ok(Err(error)) if error.is_connection_lost() => Err(error),
            outcome => Ok(matches!(outcome, Ok(Ok(())))),
        }
    }
}

impl CheckError<MachineError> {
    fn is_final(&self, machine: &Machine) -> bool {
        match self {
            Self::Request(_) => true,
            Self::Reach(_) if machine.is_disconnected() => true,
            Self::Reach(MachineError::Connection(source)) => !source.is_retryable(),
            Self::ProcessEnded | Self::Exchange(_) | Self::Answered { .. } | Self::Stalled | Self::Health(_) | Self::Reach(_) => false,
        }
    }
}

fn not_ready(id: &ServiceId, check: &Check, within: Duration) -> impl FnOnce(CheckError<MachineError>) -> ServiceError {
    move |source| ServiceError::NotReady { service: id.name.clone(), check: check.clone(), within, source: Box::new(source) }
}

fn probe_timeout(within: Duration) -> Duration { (within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }

async fn ask(machine: &Machine, scope: Scope, check: &Check, until: Instant) -> Result<(), CheckError<MachineError>> {
    let run = async |words: &NEVec<String>| {
        let left = until.saturating_duration_since(Instant::now()).as_secs().saturating_add(1);
        let reaper = (!machine.is_local()).then(|| ["timeout".to_owned(), "-s".to_owned(), "KILL".to_owned(), left.to_string()]);
        machine.with_privilege(scope.into()).exec(reaper.into_iter().flatten().chain(words.iter().cloned())).await.map(drop)
    };
    check.ask(None, until, |server: SocketAddr| machine.connect(server), run).await
}

async fn wait_for_main_process_exit() {
    cfg_select! {
        target_os = "linux" => {
            use rustix::io::Errno;
            use rustix::process::{Pid, PidfdFlags, pidfd_open};
            use tokio::net::unix::pipe::Receiver;

            let main = std::env::var("MAINPID").ok().and_then(|pid| Pid::from_raw(pid.parse().ok()?));
            let watched = main.map(|pid| pidfd_open(pid, PidfdFlags::NONBLOCK).map_err(std::io::Error::from).and_then(Receiver::from_owned_fd_unchecked));
            match watched {
                Some(Ok(process)) => drop(process.readable().await),
                Some(Err(gone)) if Errno::from_io_error(&gone) == Some(Errno::SRCH) => (),
                Some(Err(_)) | None => pending().await,
            }
        }
        _ => pending().await,
    }
}
