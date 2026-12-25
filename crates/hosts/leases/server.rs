use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::task::Poll;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jsonrpsee_types::Id;
use serde::de::IgnoredAny;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::{sleep_until, timeout};
use tokio_util::codec::FramedRead;
use tokio_util::sync::CancellationToken;

mod connections;
mod exclusive;
mod shared;

pub use self::exclusive::{Exclusive, ExclusiveOutcome};
use self::shared::{Due, SharedLeases};
use crate::protocol::{self, Frame};
use crate::{LeaseError, LeaseKey, LeaseState};

// --- [TYPES] ---------------------------------------------------------------------------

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
    let answer = started.map_err(|error| protocol::internal(Report::new(error))).and_then(|()| protocol::success(&Id::Null, &"listening", protocol::FRAME_LIMIT));
    writeln!(output, "{}", protocol::response(&Id::Null, answer, protocol::FRAME_LIMIT)?)?;
    Ok(output.flush()?)
}

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    protocol::answer_to::<IgnoredAny>(&Id::Null, &mut FramedRead::new(input, Frame::new(protocol::FRAME_LIMIT))).await.map(drop)
}

pub async fn serve<S: AsyncRead + AsyncWrite, C: Error>(
    incoming: impl Stream<Item = io::Result<S>>,
    policy: Policy,
    clean: impl AsyncFn(&LeaseKey) -> Result<(), C>,
    idle: impl AsyncFn() -> Result<(), LeaseError>,
    shutdown: impl Future<Output = ()>,
) -> Outcome<C> {
    let (leases, changed, freed) = (&Mutex::new(SharedLeases::new(policy)), &Notify::new(), &Notify::new());
    let draining = CancellationToken::new();
    let clean = async |key: LeaseKey| {
        let limit = policy.cleanup_timeout.unwrap_or(Duration::MAX);
        let cleaned = timeout(limit, clean(&key)).await;
        let failure = match &cleaned {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Report::new(error).to_string()),
            Err(_) => Some(LeaseError::Timeout { operation: "the cleanup", limit }.to_string()),
        };
        failure.iter().for_each(|reason| tracing::warn!(%key, %reason, "lease cleanup failed"));
        leases.lock().cleaned(&key, failure);
        freed.notify_waiters();
        cleaned.ok().and_then(Result::err).map(|error| (key, error))
    };
    let queued = stream::poll_fn(|_| {
        let next = leases.lock().schedule(1).pop();
        match next {
            None if !draining.is_cancelled() => Poll::Pending,
            next => Poll::Ready(next),
        }
    });
    let mut cleanups = pin!(queued.map(&clean).buffer_unordered(policy.cleanup_concurrency.get()));
    let mut failed_cleanups = BTreeMap::new();
    let stop = {
        let connections = incoming
            .filter_map(async |accepted| match accepted {
                Err(error) if let Some(pause) = retry_after(&error, policy.retry_delay) => {
                    tracing::warn!(%error, "could not accept a lease connection");
                    timeout(pause, freed.notified()).await.unwrap_or_default();
                    None
                }
                accepted => Some(accepted),
            })
            .enumerate()
            .map(|(connection, accepted)| {
                accepted.map_err(LeaseError::from).map(|stream| {
                    leases.lock().connect();
                    changed.notify_one();
                    async move {
                        let served = connections::serve(connection, stream, leases, changed, policy).await;
                        served.unwrap_or_else(|error| tracing::warn!(connection, error = %Report::new(error), "lease connection failed"));
                        leases.lock().disconnect(connection);
                        freed.notify_waiters();
                        Ok::<_, LeaseError>(())
                    }
                })
            })
            .try_buffer_unordered(policy.max_connections.map_or(usize::MAX, NonZero::get))
            .fuse();
        let mut connections = pin!(connections);
        let mut shutdown = pin!(shutdown);
        loop {
            let Due { wake, idle: idle_at, drained } = leases.lock().expire();
            let stopping = async |at| {
                sleep_until(at).await;
                idle().await
            };
            tokio::select! {
                biased;
                () = &mut shutdown => break Ok(Stop::Shutdown),
                () = ready(()), if drained && connections.is_done() => break Ok(Stop::Closed),
                failed = cleanups.next() => failed_cleanups.extend(failed.flatten()),
                ended = connections.try_next(), if !connections.is_done() => match ended {
                    Ok(_) => (),
                    Err(error) => break Err(error),
                },
                () = changed.notified() => (),
                Some(()) = OptionFuture::from(wake.map(sleep_until)) => (),
                Some(ended) = OptionFuture::from(idle_at.map(stopping)) => break ended.map(|()| Stop::Idle),
            }
        }
    };
    leases.lock().drain();
    draining.cancel();
    let limit = policy.shutdown_drain.unwrap_or(Duration::MAX);
    let remaining_cleanups = cleanups.for_each(|failed| {
        failed_cleanups.extend(failed);
        ready(())
    });
    let drained = timeout(limit, remaining_cleanups).await.map_err(|_| LeaseError::Timeout { operation: "cleanup before shutdown", limit });
    let remaining = leases.lock().snapshot();
    Outcome { stop: stop.and_then(|stop| drained.map(|()| stop)), failed_cleanups, remaining }
}

fn retry_after(error: &io::Error, exhausted: Duration) -> Option<Duration> {
    match error.kind() {
        ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionReset
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkDown
        | ErrorKind::NetworkUnreachable
        | ErrorKind::Interrupted
        | ErrorKind::WouldBlock => Some(Duration::ZERO),
        ErrorKind::OutOfMemory | ErrorKind::TooManyOpenFiles => Some(exhausted),
        _ => cfg_select! {
            unix => (rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NOBUFS)).then_some(exhausted),
            _ => None,
        },
    }
}
