use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, Stream, StreamExt};
use jsonrpsee_types::Id;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::{sleep, sleep_until, timeout};
use tokio_util::codec::FramedRead;

mod connections;
mod exclusive;
mod shared;

pub use self::exclusive::{Exclusive, ExclusiveOutcome};
use self::shared::{Due, SharedLeases};
use crate::protocol::{self, Frame};
use crate::{LeaseError, LeaseKey, LeaseState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Startup {
    Listening,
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

pub fn report_ready(mut output: impl Write, started: Result<(), &dyn Error>) -> Result<(), LeaseError> {
    let answer = started.map_err(|error| protocol::internal(Report::new(error))).and_then(|()| protocol::success(&Id::Null, &Startup::Listening, protocol::FRAME_LIMIT));
    writeln!(output, "{}", protocol::response(&Id::Null, answer, protocol::FRAME_LIMIT)?)?;
    Ok(output.flush()?)
}

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let Startup::Listening = protocol::answer_to(&Id::Null, &mut FramedRead::new(input, Frame::new(protocol::FRAME_LIMIT))).await?;
    Ok(())
}

pub async fn serve<S: AsyncRead + AsyncWrite, C: Error>(
    incoming: impl Stream<Item = io::Result<S>>,
    policy: Policy,
    clean: impl AsyncFn(&LeaseKey) -> Result<(), C>,
    idle: impl AsyncFn() -> Result<(), LeaseError>,
    shutdown: impl Future<Output = ()>,
) -> Outcome<C> {
    let (leases, changed) = (Mutex::new(SharedLeases::new(policy)), Notify::new());
    let mut failed_cleanups = BTreeMap::new();
    let clean = async |key: LeaseKey| {
        let limit = policy.cleanup_timeout.unwrap_or(Duration::MAX);
        let (reason, error) = match timeout(limit, clean(&key)).await {
            Ok(Ok(())) => (None, None),
            Ok(Err(error)) => (Some(Report::new(&error).to_string()), Some(error)),
            Err(_) => (Some(format!("cleanup timed out after {limit:?}")), None),
        };
        reason.iter().for_each(|reason| tracing::warn!(%key, %reason, "lease cleanup failed"));
        leases.lock().cleaned(&key, reason);
        error.map(|error| (key, error))
    };
    let mut cleanups = FuturesUnordered::new();
    let start = |running: &mut FuturesUnordered<_>| running.extend(leases.lock().schedule(policy.cleanup_concurrency.get() - running.len()).into_iter().map(&clean));
    let mut stop = {
        let mut connections = FuturesUnordered::new();
        let mut accepting = true;
        let incoming = incoming.filter_map(async |accepted| match accepted {
            Err(error) if is_transient(&error) => {
                tracing::warn!(%error, "could not accept a lease connection");
                sleep(Duration::from_millis(250)).await;
                None
            }
            accepted => Some(accepted),
        });
        let incoming = incoming.enumerate();
        tokio::pin!(incoming, shutdown);
        loop {
            let Due { wake, idle: idle_at, drained } = leases.lock().expire();
            start(&mut cleanups);
            if !accepting && drained {
                break Ok(Stop::Closed);
            }
            let stopping = async |at| {
                sleep_until(at).await;
                idle().await
            };
            tokio::select! {
                biased;
                () = &mut shutdown => break Ok(Stop::Shutdown),
                Some((connection, result)) = connections.next() => {
                    if let Err(error) = result {
                        tracing::warn!(connection, error = %Report::new(&error), "lease connection failed");
                    }
                    leases.lock().disconnect(connection);
                }
                () = changed.notified() => (),
                Some(failed) = cleanups.next() => failed_cleanups.extend(failed),
                accepted = incoming.next(), if accepting && policy.max_connections.is_none_or(|limit| connections.len() < limit.get()) => match accepted {
                    Some((connection, Ok(stream))) => {
                        leases.lock().connect();
                        connections.push(connections::serve(connection, stream, &leases, &changed, policy).map(move |ended| (connection, ended)));
                    }
                    Some((_, Err(error))) => break Err(error.into()),
                    None => accepting = false,
                },
                Some(()) = OptionFuture::from(wake.map(sleep_until)) => (),
                Some(ended) = OptionFuture::from(idle_at.map(stopping)) => break ended.map(|()| Stop::Idle),
            }
        }
    };
    leases.lock().drain();
    let limit = policy.shutdown_drain.unwrap_or(Duration::MAX);
    let drain = async {
        start(&mut cleanups);
        while let Some(failed) = cleanups.next().await {
            failed_cleanups.extend(failed);
            start(&mut cleanups);
        }
    };
    if timeout(limit, drain).await.is_err() {
        stop = stop.and(Err(LeaseError::Timeout { operation: "cleanup before shutdown", limit }));
    }
    let remaining = leases.lock().snapshot();
    Outcome { stop, failed_cleanups, remaining }
}

fn is_transient(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::OutOfMemory | ErrorKind::TooManyOpenFiles)
        || cfg_select! {
            unix => rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NOBUFS),
            _ => false,
        }
}
