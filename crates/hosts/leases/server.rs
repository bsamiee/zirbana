use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use jsonrpsee_types::{ErrorObjectOwned, Id};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};

mod connections;
mod exclusive;
mod shared;

pub use self::exclusive::{Exclusive, ExclusiveOutcome};
use self::shared::SharedLeases;
use crate::protocol::{self, Channel};
use crate::{LeaseError, LeaseKey, LeaseState};

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub fn listening(self) -> Result<(), LeaseError> { self.report(protocol::success(&Id::Null, &Startup::Listening, protocol::FRAME_LIMIT.get())) }

    pub fn failed(self, error: &dyn core::error::Error) -> Result<(), LeaseError> { self.report(Err(protocol::internal(Report::new(error)))) }

    fn report(mut self, frame: Result<String, ErrorObjectOwned>) -> Result<(), LeaseError> {
        writeln!(self.0, "{}", frame.or_else(|error| protocol::refusal(&Id::Null, &error, protocol::FRAME_LIMIT.get()))?)?;
        Ok(self.0.flush()?)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub grace: Duration,
    pub idle: Option<Duration> = None,
    pub cleanup_concurrency: NonZero<usize> = NonZero::<usize>::MIN,
    pub frame_limit: NonZero<usize> = protocol::FRAME_LIMIT,
    pub max_connections: Option<NonZero<usize>> = None,
    pub max_pending: NonZero<usize> = protocol::PENDING,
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
    pub stop: Result<Stop, LeaseError>,
    pub failed_cleanups: BTreeMap<LeaseKey, C>,
    pub remaining: BTreeMap<LeaseKey, LeaseState>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let Startup::Listening = Channel::new(input, protocol::FRAME_LIMIT, 0).answer(&Id::Null).await?;
    Ok(())
}

pub async fn serve<S, C>(incoming: impl Stream<Item = io::Result<S>>, policy: Policy, clean: impl AsyncFn(&LeaseKey) -> Result<(), C>, shutdown: impl Future<Output = ()>) -> Outcome<C>
where
    S: AsyncRead + AsyncWrite + Unpin,
    C: core::error::Error,
{
    drive(incoming, policy, clean, async || Ok(()), shutdown).await.0
}

pub(crate) async fn drive<S, C, G>(
    incoming: impl Stream<Item = io::Result<S>>,
    policy: Policy,
    clean: impl AsyncFn(&LeaseKey) -> Result<(), C>,
    claim: impl AsyncFn() -> Result<G, LeaseError>,
    shutdown: impl Future<Output = ()>,
) -> (Outcome<C>, Option<G>)
where
    S: AsyncRead + AsyncWrite + Unpin,
    C: core::error::Error,
{
    let (dispatch, mut commands) = mpsc::unbounded_channel();
    let mut cleanups = FuturesUnordered::new();
    let mut table = SharedLeases::new(policy);
    let mut failed_cleanups = BTreeMap::new();
    let clean = async |key: LeaseKey| {
        let cleaned = match policy.cleanup_timeout {
            Some(limit) => timeout(limit, clean(&key)).await.map_err(|_| (format!("cleanup timed out after {limit:?}"), None)),
            None => Ok(clean(&key).await),
        };
        let failed = cleaned.and_then(|result| result.map_err(|error| (Report::new(&error).to_string(), Some(error)))).err();
        failed.iter().for_each(|(reason, _)| tracing::warn!(%key, %reason, "lease cleanup failed"));
        (key, failed.unzip())
    };
    let mut settle = |leases: &mut SharedLeases, (key, (reason, error)): (LeaseKey, (Option<String>, Option<Option<C>>))| {
        leases.cleaned(&key, reason, Instant::now());
        failed_cleanups.extend(error.flatten().map(|error| (key, error)));
    };
    let (mut stop, guard) = {
        let mut connections = FuturesUnordered::new();
        let retry = ExponentialBuilder::new().with_min_delay(Duration::from_millis(25)).with_max_delay(Duration::from_secs(1)).without_max_times();
        let (mut waits, mut accepting, mut resume, mut claiming) = (retry.build(), true, None, None);
        let incoming = incoming.enumerate();
        tokio::pin!(incoming, shutdown);
        loop {
            let now = Instant::now();
            table.expire(now);
            cleanups.extend(table.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            if !accepting && table.drained() {
                break (Ok(Stop::Closed), None);
            }
            resume = resume.filter(|at| *at > now);
            claiming = table.idle_at.is_some_and(|at| at <= now).then(|| claiming.take().unwrap_or_else(|| Box::pin(claim())));
            let wake = table.wake().into_iter().chain(resume).chain(table.idle_at.filter(|at| *at > now)).min();
            tokio::select! {
                biased;
                () = &mut shutdown => break (Ok(Stop::Shutdown), None),
                Some((connection, result)) = connections.next() => {
                    if let Err(error) = result {
                        tracing::warn!(connection, error = %Report::new(&error), "lease connection failed");
                    }
                    table.disconnect(connection, Instant::now());
                }
                Some(call) = commands.recv() => table.command(call, Instant::now()),
                Some(completion) = cleanups.next() => settle(&mut table, completion),
                accepted = incoming.next(), if accepting && resume.is_none() && policy.max_connections.is_none_or(|limit| connections.len() < limit.get()) => match accepted {
                    Some((connection, Ok(stream))) => {
                        waits = retry.build();
                        table.connect();
                        connections.push(connections::serve(connection, stream, &dispatch, policy));
                    }
                    Some((_, Err(error))) => match error.kind() {
                        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted => (),
                        _ if listener_busy(&error) => {
                            let wait = waits.next().unwrap_or_default();
                            tracing::warn!(%error, ?wait, "lease listener temporarily busy");
                            resume = Instant::now().checked_add(wait);
                        }
                        _ => break (Err(error.into()), None),
                    },
                    None => accepting = false,
                },
                Some(()) = OptionFuture::from(wake.map(sleep_until)) => (),
                Some(claimed) = OptionFuture::from(claiming.as_mut()) => break match claimed {
                    Ok(guard) => (Ok(Stop::Idle), Some(guard)),
                    Err(error) => (Err(error), None),
                },
            }
        }
    };
    table.drain(Instant::now());
    let drain = async {
        loop {
            cleanups.extend(table.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            match cleanups.next().await {
                Some(completion) => settle(&mut table, completion),
                None => break,
            }
        }
    };
    match policy.shutdown_drain {
        Some(limit) =>
            if timeout(limit, drain).await.is_err() {
                stop = stop.and(Err(LeaseError::Timeout { operation: "cleanup before shutdown", limit }));
            },
        None => drain.await,
    }
    (Outcome { stop, failed_cleanups, remaining: table.snapshot(Instant::now()) }, guard)
}

fn listener_busy(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::OutOfMemory | ErrorKind::TooManyOpenFiles)
        || cfg_select! {
            unix => rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NOBUFS),
            _ => false,
        }
}
