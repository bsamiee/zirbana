use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, stream};
use jsonrpsee_types::Id;
use serde::de::IgnoredAny;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use tokio_util::codec::FramedRead;

mod connections;
mod exclusive;
mod shared;

pub use self::exclusive::{Exclusive, ExclusiveOutcome};
use self::shared::SharedLeases;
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
    let (leases, changed, joined) = (&Mutex::new(SharedLeases::new(policy)), &Notify::new(), &Notify::new());
    let due = stream::unfold((), async |()| {
        loop {
            let next = leases.lock().start();
            match next {
                ControlFlow::Break(key) => break key.map(|key| (key, ())),
                ControlFlow::Continue(wait) => timeout(wait, changed.notified()).await.unwrap_or_default(),
            }
        }
    });
    let cleanups = due.map(async |key: LeaseKey| {
        let cleaned = clean(&key).await.inspect_err(|error| tracing::warn!(%key, error = %Report::new(error), "lease cleanup failed"));
        leases.lock().cleaned(key, cleaned);
        changed.notify_one();
    });
    let mut cleanups = pin!(cleanups.buffer_unordered(policy.cleanup_concurrency.get()));
    let stop = {
        let connections = incoming
            .filter_map(async |accepted| match accepted {
                Ok(stream) => Some(stream),
                Err(error) => {
                    tracing::warn!(%error, "could not accept a lease connection");
                    OptionFuture::from((!ended_before_accept(&error)).then(|| sleep(Duration::from_secs(1)))).await;
                    None
                }
            })
            .enumerate()
            .map(|(connection, stream)| {
                leases.lock().connect();
                joined.notify_one();
                async move {
                    let served = connections::serve(connection, stream, leases, changed, policy).await;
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
            let unused = leases.lock().is_unused();
            let leaving = policy.idle.filter(|_| unused).map(async |limit| {
                sleep(limit).await;
                idle().await
            });
            tokio::select! {
                biased;
                () = &mut shutdown => break Ok(Stop::Shutdown),
                () = ready(()), if unused && connections.is_done() => break Ok(Stop::Closed),
                Some(()) = cleanups.next() => (),
                _ = connections.next(), if !connections.is_done() => (),
                () = joined.notified() => (),
                Some(left) = OptionFuture::from(leaving) => break left.map(|()| Stop::Idle),
            }
        }
    };
    leases.lock().drain();
    changed.notify_one();
    let limit = policy.shutdown_drain.unwrap_or(Duration::MAX);
    let drained = timeout(limit, cleanups.for_each(ready)).await.map_err(|_| LeaseError::Timeout { operation: "cleanup before shutdown", limit });
    let (failed_cleanups, remaining) = leases.lock().finish();
    Outcome { stop: stop.and_then(|stop| drained.map(|()| stop)), failed_cleanups, remaining }
}

fn ended_before_accept(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::HostUnreachable | ErrorKind::NetworkDown | ErrorKind::NetworkUnreachable | ErrorKind::Interrupted)
}
