use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use jsonrpsee_types::Id;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};

use crate::wire::{self, Channel};
use crate::{Label, LeaseState, SessionError};

mod connection;
mod ledger;

use ledger::Ledger;

// --- [READINESS] -----------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Startup {
    Listening,
}

#[derive(Debug)]
pub struct Readiness<W>(W);

impl<W: Write> Readiness<W> {
    #[must_use]
    pub const fn new(writer: W) -> Self { Self(writer) }

    pub fn listening(mut self) -> Result<(), SessionError> {
        self.0.write_all(&wire::response(&Id::Null, &Startup::Listening, wire::FRAME_LIMIT)?)?;
        self.0.flush()?;
        Ok(())
    }

    pub fn failed(mut self, error: &dyn core::error::Error) -> Result<(), SessionError> {
        self.0.write_all(&wire::refusal(&Id::Null, &wire::internal(Report::new(error)), wire::FRAME_LIMIT)?)?;
        self.0.flush()?;
        Ok(())
    }
}

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), SessionError> {
    let Startup::Listening = Channel::new(input, wire::FRAME_LIMIT, 0).answer(&Id::Null).await?;
    Ok(())
}

// --- [SERVER] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub grace: Duration,
    pub idle: Option<Duration> = None,
    pub cleanup_concurrency: NonZero<usize> = NonZero::<usize>::MIN,
    pub frame_limit: NonZero<usize> = wire::FRAME_LIMIT,
    pub max_connections: Option<NonZero<usize>> = None,
    pub max_pending: NonZero<usize> = wire::PENDING,
    pub connection_timeout: Option<Duration> = None,
    pub write_timeout: Option<Duration> = None,
    pub cleanup_timeout: Option<Duration> = None,
    pub shutdown_drain: Option<Duration> = None,
    pub cleanup_retries: u32 = 0,
    pub retry_delay: Duration = Duration::from_secs(1),
    pub clean_on_shutdown: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Idle,
    Shutdown,
    Closed,
}

#[derive(Debug)]
pub struct Outcome<C> {
    pub stop: Result<Stop, SessionError>,
    pub failed_cleanups: Vec<(Label, C)>,
    pub remaining: BTreeMap<Label, LeaseState>,
}

pub async fn serve<S, C>(incoming: impl Stream<Item = io::Result<S>>, policy: Policy, clean: impl AsyncFn(&Label) -> Result<(), C>, shutdown: impl Future<Output = ()>) -> Outcome<C>
where
    S: AsyncRead + AsyncWrite + Unpin,
    C: core::error::Error,
{
    drive(incoming, policy, clean, || Ok(Some(())), shutdown).await.0
}

pub(crate) async fn drive<S, C, G>(
    incoming: impl Stream<Item = io::Result<S>>,
    policy: Policy,
    clean: impl AsyncFn(&Label) -> Result<(), C>,
    idle: impl Fn() -> Result<Option<G>, SessionError>,
    shutdown: impl Future<Output = ()>,
) -> (Outcome<C>, Option<G>)
where
    S: AsyncRead + AsyncWrite + Unpin,
    C: core::error::Error,
{
    let (dispatch, mut commands) = mpsc::unbounded_channel();
    let mut cleanups = FuturesUnordered::new();
    let mut ledger = Ledger::new(policy, Instant::now());
    let mut failures = BTreeMap::new();
    let clean = async |label: Label| {
        let effect = clean(&label);
        let result = match policy.cleanup_timeout {
            Some(wait) if Instant::now().checked_add(wait).is_some() => tokio::time::timeout(wait, effect).await.ok(),
            Some(_) | None => Some(effect.await),
        };
        (label, result)
    };
    let timer = sleep(Duration::ZERO);
    tokio::pin!(timer, shutdown);
    let (mut stop, guard) = {
        let mut connections = FuturesUnordered::new();
        let (mut next, mut accepting, mut resume, mut armed) = (0_u64, true, None, None);
        let retry = ExponentialBuilder::new().with_min_delay(Duration::from_millis(25)).with_max_delay(Duration::from_secs(1)).without_max_times();
        let (mut waits, mut idle_waits) = (retry.build(), retry.build());
        tokio::pin!(incoming);
        loop {
            let now = Instant::now();
            ledger.expire(now);
            cleanups.extend(ledger.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            if !accepting && ledger.drained() {
                break (Ok(Stop::Closed), None);
            }
            let wake = ledger.wake().into_iter().chain(resume).min();
            if wake != armed {
                if let Some(deadline) = wake {
                    timer.as_mut().reset(deadline);
                }
                armed = wake;
            }
            tokio::select! {
                biased;
                () = &mut shutdown => break (Ok(Stop::Shutdown), None),
                Some((id, result)) = connections.next() => {
                    if let Err(error) = result {
                        tracing::warn!(connection = id, error = %Report::new(&error), "session connection failed");
                    }
                    ledger.disconnect(id, Instant::now());
                }
                Some(call) = commands.recv() => ledger.command(call, Instant::now()),
                Some(completion) = cleanups.next() => settled(&mut ledger, &mut failures, completion, policy.cleanup_timeout, false),
                accepted = incoming.next(), if accepting && resume.is_none() && policy.max_connections.is_none_or(|limit| connections.len() < limit.get()) => match accepted {
                    Some(Ok(stream)) => {
                        let id = next;
                        next = next.wrapping_add(1);
                        waits = retry.build();
                        idle_waits = retry.build();
                        ledger.connect(id);
                        connections.push(connection::serve(id, stream, &dispatch, policy));
                    }
                    Some(Err(error)) => match error.kind() {
                        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted => (),
                        _ if listener_busy(&error) => {
                            let wait = waits.next().unwrap_or_default();
                            tracing::warn!(%error, ?wait, "session listener temporarily busy");
                            resume = Instant::now().checked_add(wait);
                        }
                        _ => break (Err(error.into()), None),
                    },
                    None => accepting = false,
                },
                () = &mut timer, if armed.is_some() => {
                    armed = None;
                    let observed = Instant::now();
                    resume = resume.filter(|at| *at > observed);
                    if ledger.idle_at().is_some_and(|at| at <= observed) {
                        match idle() {
                            Ok(Some(guard)) => break (Ok(Stop::Idle), Some(guard)),
                            Ok(None) => ledger.defer_idle(observed, idle_waits.next().unwrap_or_default()),
                            Err(error) => break (Err(error), None),
                        }
                    }
                }
            }
        }
    };
    let now = Instant::now();
    ledger.drain(now);
    let drain = async {
        loop {
            cleanups.extend(ledger.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            match cleanups.next().await {
                Some(completion) => settled(&mut ledger, &mut failures, completion, policy.cleanup_timeout, true),
                None => break,
            }
        }
    };
    match policy.shutdown_drain.and_then(|duration| now.checked_add(duration)) {
        Some(until) => tokio::select! {
            biased;
            () = drain => (),
            () = sleep_until(until) => stop = stop.and(Err(SessionError::DrainTimeout { timeout: policy.shutdown_drain.unwrap_or_default() })),
        },
        None => drain.await,
    }
    (Outcome { stop, failed_cleanups: failures.into_iter().collect(), remaining: ledger.snapshot(Instant::now()) }, guard)
}

fn listener_busy(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::OutOfMemory | ErrorKind::TooManyOpenFiles)
        || cfg_select! {
            unix => rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NOBUFS),
            _ => false,
        }
}

fn settled<C: core::error::Error>(ledger: &mut Ledger, failures: &mut BTreeMap<Label, C>, (label, result): (Label, Option<Result<(), C>>), timeout: Option<Duration>, draining: bool) {
    let failure = match result {
        Some(Ok(())) => None,
        Some(Err(error)) => {
            let reason = Report::new(&error).to_string();
            failures.insert(label.clone(), error);
            Some(reason)
        }
        None => timeout.map(|timeout| format!("cleanup timed out after {timeout:?}")),
    };
    if let Some(reason) = &failure {
        tracing::warn!(%label, %reason, "session cleanup failed");
    }
    ledger.cleaned(label, failure, Instant::now(), draining);
}
