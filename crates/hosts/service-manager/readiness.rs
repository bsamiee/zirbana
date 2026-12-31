use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
#[cfg(target_os = "linux")]
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future;
use nonempty_collections::NEVec;
#[cfg(target_os = "linux")]
use rustix::io::Errno;
#[cfg(target_os = "linux")]
use rustix::process::{Pid, PidfdFlags, pidfd_open};
#[cfg(target_os = "linux")]
use tokio::net::unix::pipe::Receiver;
use tokio::time::{self, Instant};
use zirbana_machine::{Machine, MachineError};

use crate::checks::{CheckError, HealthError};
use crate::errors::ServiceError;
use crate::service::Readiness;
use crate::supervision::{Check, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

impl CheckError<MachineError> {
    const fn is_answer(&self) -> bool { matches!(self, Self::Answered { .. } | Self::Health(HealthError::NotServing(_) | HealthError::Refused(_)) | Self::Reach(MachineError::Command { .. })) }

    fn is_final(&self, machine: &Machine) -> bool {
        match self {
            Self::Request(_) => true,
            Self::Reach(_) if machine.is_disconnected() => true,
            Self::Reach(MachineError::Connection(source)) => !source.is_retryable(),
            Self::ProcessEnded | Self::Exchange(_) | Self::Answered { .. } | Self::Stalled | Self::Health(_) | Self::Reach(_) => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let ended = async { if machine.is_local() { wait_for_main_process_exit().await } else { pending().await } };
    wait_until_ready_or_exit(ended, machine, scope, name, readiness).await
}

pub(crate) async fn wait_until_ready_or_exit(ended: impl Future<Output = ()>, machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let Readiness::Check { check, within, .. } = readiness else { return Ok(()) };
    let within = *within;
    let probing = async {
        match check {
            Check::Tcp(_) | Check::Http { .. } | Check::Grpc { .. } => ask_loopback(machine, scope, check, within).await,
            Check::Command(_) => retry(machine, within, async |left| ask(machine, scope, check, Ipv4Addr::LOCALHOST.into(), left).await).await,
        }
    };
    let outcome = tokio::select! {
        biased;
        () = ended => Err(CheckError::ProcessEnded),
        outcome = probing => outcome,
    };
    outcome.map_err(not_ready(name, check, within))
}

fn not_ready(service: &str, check: &Check, within: Duration) -> impl FnOnce(CheckError<MachineError>) -> ServiceError {
    move |source| ServiceError::NotReady { service: service.to_owned(), check: check.clone(), within, source: Box::new(source) }
}

pub(crate) async fn is_ready(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<bool, ServiceError> {
    let probe = match readiness {
        Readiness::Check { check: check @ Check::Command(_), within, .. } => Ok(ask(machine, scope, check, Ipv4Addr::LOCALHOST.into(), *within).await.map_err(not_ready(name, check, *within))),
        Readiness::Notify { within } | Readiness::Check { within, .. } => time::timeout(probe_timeout(*within), wait_until_ready_or_exit(pending(), machine, scope, name, readiness)).await,
    };
    match probe {
        Ok(Err(error)) if error.is_connection_lost() => Err(error),
        outcome => Ok(matches!(outcome, Ok(Ok(())))),
    }
}

fn probe_timeout(within: Duration) -> Duration { (within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }

async fn retry(machine: &Machine, within: Duration, attempt: impl AsyncFn(Duration) -> Result<(), CheckError<MachineError>>) -> Result<(), CheckError<MachineError>> {
    const SHORTEST: Duration = Duration::from_millis(10);
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let mut last = CheckError::Stalled;
    let repeating = async {
        let mut pauses = ExponentialBuilder::default().with_min_delay(SHORTEST).with_max_delay(Duration::from_secs(1)).without_max_times().build();
        loop {
            match attempt(left()).await {
                Err(CheckError::Stalled) if last.is_answer() => (),
                Err(error) if !error.is_final(machine) => last = error,
                outcome => break outcome,
            }
            time::sleep(pauses.next().unwrap_or_default().min(left() / 2).max(SHORTEST)).await;
        }
    };
    time::timeout(within, repeating).await.unwrap_or(Err(last))
}

async fn wait_for_main_process_exit() {
    cfg_select! {
        target_os = "linux" => {
            let main = std::env::var("MAINPID").ok().and_then(|pid| Pid::from_raw(pid.parse().ok()?));
            let watched = main.map(|pid| pidfd_open(pid, PidfdFlags::NONBLOCK).map_err(io::Error::from).and_then(Receiver::from_owned_fd_unchecked));
            match watched {
                Some(Ok(process)) => drop(process.readable().await),
                Some(Err(gone)) if Errno::from_io_error(&gone) == Some(Errno::SRCH) => (),
                Some(Err(_)) | None => pending().await,
            }
        }
        _ => pending().await,
    }
}

// --- [ANSWERS]

async fn ask(machine: &Machine, scope: Scope, check: &Check, address: IpAddr, left: Duration) -> Result<(), CheckError<MachineError>> {
    let connect = async |port: NonZero<u16>| {
        let address = SocketAddr::new(address, port.get());
        Ok((address, machine.connect(address).await?))
    };
    let run = async |words: &NEVec<String>| {
        let reaper = (!machine.is_local()).then(|| ["timeout".to_owned(), "-s".to_owned(), "KILL".to_owned(), left.as_secs().saturating_add(1).to_string()]);
        machine.with_privilege(scope.into()).exec(reaper.into_iter().flatten().chain(words.iter().cloned())).await.map(drop)
    };
    check.ask(Instant::now() + left, connect, run).await
}

async fn ask_loopback(machine: &Machine, scope: Scope, check: &Check, within: Duration) -> Result<(), CheckError<MachineError>> {
    let looking = |address: IpAddr| Box::pin(retry(machine, within, async move |_| ask(machine, scope, check, address, probe_timeout(within)).await));
    match future::select(looking(Ipv6Addr::LOCALHOST.into()), looking(Ipv4Addr::LOCALHOST.into())).await {
        future::Either::Left((Err(first), other)) | future::Either::Right((Err(first), other)) =>
            other.await.map_err(|last| if last.is_answer() || matches!(first, CheckError::Reach(_)) { last } else { first }),
        ready => ready.factor_first().0,
    }
}
