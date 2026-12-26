use core::{error::Error, future::ready, num::NonZero, ops::ControlFlow, pin::pin, time::Duration};
use std::io::{self, Write};
use std::sync::nonpoison::Mutex;
use std::{collections::BTreeMap, error::Report};

use futures::{Stream, StreamExt, future::OptionFuture, stream};
use jsonrpsee_types::Id;
use serde::de::IgnoredAny;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use tokio_util::codec::FramedRead;

use self::shared::SharedLeases;
use crate::protocol::{self, Frame};
use crate::{LeaseError, LeaseKey, LeaseState};

// --- [MODULES] -------------------------------------------------------------------------

mod connection;
mod exclusive;
mod shared;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub grace: Duration,
    pub idle: Option<Duration> = None,
    pub cleanup_concurrency: NonZero<usize> = NonZero::<usize>::MIN,
    pub frame_limit: NonZero<usize> = protocol::DEFAULT_FRAME_LIMIT,
    pub max_connections: Option<NonZero<usize>> = None,
    pub max_pending: NonZero<usize> = protocol::DEFAULT_MAX_PENDING,
    pub connection_timeout: Option<Duration> = None,
    pub write_timeout: Option<Duration> = None,
    pub shutdown_drain: Option<Duration> = None,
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
    let answer = started.map_err(|error| protocol::internal(Report::new(error))).and_then(|()| protocol::success(&Id::Null, &"listening", protocol::DEFAULT_FRAME_LIMIT));
    writeln!(output, "{}", protocol::response(&Id::Null, answer, protocol::DEFAULT_FRAME_LIMIT)?)?;
    Ok(output.flush()?)
}

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let (_, started) = protocol::answer::<IgnoredAny>(&mut FramedRead::new(input, Frame::new(protocol::DEFAULT_FRAME_LIMIT))).await?;
    started.map(drop)
}

pub async fn serve<S: AsyncRead + AsyncWrite, C: Error>(
    incoming: impl Stream<Item = io::Result<S>>,
    policy: Policy,
    clean: impl AsyncFn(&LeaseKey) -> Result<(), C>,
    is_awaited: impl Fn() -> bool,
    shutdown: impl Future<Output = ()>,
) -> Outcome<C> {
    let (leases, changed) = (&Mutex::new(SharedLeases::new(policy.grace)), &Notify::new());
    let due = stream::unfold((), async |()| {
        loop {
            let next = leases.lock().start_cleanup();
            match next {
                ControlFlow::Break(key) => break key.map(|key| (key, ())),
                ControlFlow::Continue(wait) => timeout(wait, changed.notified()).await.unwrap_or_default(),
            }
        }
    });
    let cleanups = due.map(async |key: LeaseKey| {
        let cleaned = clean(&key).await.inspect_err(|error| tracing::warn!(%key, error = %Report::new(error), "lease cleanup failed"));
        leases.lock().finish_cleanup(key, cleaned);
        changed.notify_one();
    });
    let mut cleanups = pin!(cleanups.buffer_unordered(policy.cleanup_concurrency.get()));
    let stop = {
        let connections = incoming
            .filter_map(async |accepted| match accepted {
                Ok(stream) => Some(stream),
                Err(error) => {
                    tracing::warn!(%error, "could not accept a lease connection");
                    sleep(Duration::from_secs(1)).await;
                    None
                }
            })
            .enumerate()
            .map(|(connection, stream)| {
                leases.lock().connections += 1;
                async move {
                    let served = connection::serve(connection, stream, leases, changed, policy).await;
                    served.unwrap_or_else(|error| tracing::warn!(connection, error = %Report::new(error), "lease connection failed"));
                    leases.lock().disconnect(connection);
                    changed.notify_one();
                }
            })
            .buffer_unordered(policy.max_connections.map_or(usize::MAX, NonZero::get))
            .fuse();
        let mut connections = pin!(connections);
        let mut shutdown = pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => break Stop::Shutdown,
                () = ready(()), if connections.is_done() && leases.lock().is_idle() => break Stop::Closed,
                Some(()) = cleanups.next() => (),
                _ = connections.next(), if !connections.is_done() => (),
                Some(()) = OptionFuture::from(policy.idle.map(sleep)) => if leases.lock().is_idle() && !is_awaited() { break Stop::Idle },
            }
        }
    };
    leases.lock().drain(policy.clean_on_shutdown);
    changed.notify_one();
    let limit = policy.shutdown_drain.unwrap_or(Duration::MAX);
    let drained = timeout(limit, cleanups.for_each(ready)).await.map_err(|_| LeaseError::Timeout { operation: "cleanup before shutdown", limit });
    let (failed_cleanups, remaining) = leases.lock().finish();
    Outcome { stop: drained.map(|()| stop), failed_cleanups, remaining }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use exclusive::Exclusive;
