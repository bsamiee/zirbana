use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind, Write};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{Either, OptionFuture};
use futures::stream::{self, FuturesUnordered};
use futures::{Stream, StreamExt};
use jsonrpsee_types::Id;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;

mod connections;
mod table;

use self::table::{Completion, ExclusiveLease, ExclusiveLeases, Job, Phase, SharedLeases};
use crate::client::{Handle, LeaseRequest};
use crate::protocol::{self, Channel, Step};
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

    pub fn listening(mut self) -> Result<(), LeaseError> {
        self.0.write_all(&protocol::response(&Id::Null, &Startup::Listening, protocol::FRAME_LIMIT)?)?;
        self.0.flush()?;
        Ok(())
    }

    pub fn failed(mut self, error: &dyn core::error::Error) -> Result<(), LeaseError> {
        self.0.write_all(&protocol::refusal(&Id::Null, &protocol::internal(Report::new(error)), protocol::FRAME_LIMIT)?)?;
        self.0.flush()?;
        Ok(())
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
    pub failed_cleanups: Vec<(LeaseKey, C)>,
    pub remaining: BTreeMap<LeaseKey, LeaseState>,
}

#[derive(Debug, Clone, Copy)]
pub struct Exclusive {
    pub concurrency: NonZero<usize>,
    pub frame_limit: NonZero<usize> = protocol::FRAME_LIMIT,
    pub max_pending: NonZero<usize> = protocol::PENDING,
}

#[derive(Debug)]
pub struct ExclusiveOutcome<L, E> {
    pub result: Result<(), LeaseError>,
    pub failed_requests: Vec<(Id<'static>, E)>,
    pub unreleased: Vec<(Handle, L, E)>,
}

impl Exclusive {
    pub async fn serve<T, R, L, V, E>(
        self,
        stream: T,
        key: &LeaseKey,
        lost: impl Future<Output = LeaseError>,
        decode: impl Fn(&[u8]) -> Result<LeaseRequest<R>, String>,
        acquire: impl AsyncFn(LeaseRequest<R>, CancellationToken) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> ExclusiveOutcome<L, E>
    where
        T: AsyncRead + AsyncWrite + Unpin,
        V: Serialize,
        E: core::error::Error,
    {
        let mut channel = Channel::new(stream, self.frame_limit, 0);
        tokio::pin!(lost);
        let greeting = async {
            channel.queue(protocol::response(&Id::Number(0), key, self.frame_limit)?);
            channel.step(false).await.map(|_| ())
        };
        let greeted = tokio::select! {
            biased;
            result = greeting => result,
            error = &mut lost => Err(LeaseError::LeaseLost(Box::new(error))),
        };
        if let Err(error) = greeted {
            return ExclusiveOutcome { result: Err(error), failed_requests: Vec::new(), unreleased: Vec::new() };
        }

        let mut phase = Phase::Open;
        let mut outcome = Ok(());
        let mut failed_requests = Vec::new();
        let mut table = ExclusiveLeases::new();
        let mut work = FuturesUnordered::new();
        loop {
            while work.len() < self.concurrency.get() {
                match table.jobs.pop_front() {
                    Some(Job::Acquire { id, handle, request, cancel }) => {
                        let acquire = &acquire;
                        work.push(Either::Left(async move {
                            let ttl = request.ttl_ms.map(|ms| Duration::from_millis(ms.get()));
                            let result = if cancel.is_cancelled() { None } else { Some(acquire(request, cancel).await) };
                            Completion::Acquired { id, handle, ttl, result }
                        }));
                    }
                    Some(Job::Release { id, handle, mut resource }) => {
                        let release = &release;
                        work.push(Either::Right(async move {
                            let result = release(&mut resource).await;
                            Completion::Released { id, handle, resource, result }
                        }));
                    }
                    None => break,
                }
            }
            let reading = phase == Phase::Open && channel.pending() < self.max_pending.get();
            let flushing = phase == Phase::Closing && work.is_empty();
            let expiry = table.expiry();
            let live = phase != Phase::Aborted;
            let step = async {
                tokio::select! {
                    frame = channel.step(reading), if live && (reading || flushing || channel.has_output()) => match frame {
                        Ok(Step::Closed) => {
                            phase = Phase::Closing;
                            ControlFlow::Continue(Ok(None))
                        }
                        Ok(Step::Flushed) if flushing => ControlFlow::Break(()),
                        Ok(Step::Flushed) => ControlFlow::Continue(Ok(None)),
                        Ok(Step::Received(frame)) => ControlFlow::Continue(table.receive(frame, &decode, self)),
                        Err(error) => ControlFlow::Continue(Err(error)),
                    },
                    Some(completed) = work.next() => ControlFlow::Continue(table.completed(completed, phase, self.frame_limit, &mut failed_requests)),
                    () = async {
                        match expiry {
                            Some(at) => sleep_until(at).await,
                            None => core::future::pending().await,
                        }
                    }, if phase == Phase::Open => {
                        table.expire(Instant::now());
                        ControlFlow::Continue(Ok(None))
                    },
                    else => ControlFlow::Break(()),
                }
            };
            let reply = tokio::select! {
                biased;
                error = &mut lost, if live => Err(LeaseError::LeaseLost(Box::new(error))),
                action = step => match action {
                    ControlFlow::Continue(reply) => reply,
                    ControlFlow::Break(()) => break,
                },
            };
            match reply {
                Ok(Some(message)) if phase != Phase::Aborted => channel.queue(message),
                Ok(_) => (),
                Err(_) if phase == Phase::Aborted => (),
                Err(error) => {
                    phase = Phase::Aborted;
                    table.cancelled.cancel();
                    outcome = match error {
                        LeaseError::Io(source) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => Ok(()),
                        other => Err(other),
                    };
                }
            }
        }
        let remaining = table.resources.into_iter().filter_map(|(handle, slot)| match slot {
            ExclusiveLease::Live { resource, .. } => Some((handle, resource)),
            ExclusiveLease::Releasing => None,
        });
        let unreleased = stream::iter(remaining)
            .map(async |(handle, mut resource)| release(&mut resource).await.err().map(|error| (handle, resource, error)))
            .buffer_unordered(self.concurrency.get())
            .filter_map(core::future::ready)
            .collect()
            .await;
        ExclusiveOutcome { result: outcome, failed_requests, unreleased }
    }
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
    let mut table = SharedLeases::new(policy, Instant::now());
    let mut failures = BTreeMap::new();
    let clean = async |key: LeaseKey| {
        let effect = clean(&key);
        let result = match policy.cleanup_timeout {
            Some(wait) if Instant::now().checked_add(wait).is_some() => tokio::time::timeout(wait, effect).await.ok(),
            Some(_) | None => Some(effect.await),
        };
        (key, result)
    };
    let timer = sleep(Duration::ZERO);
    tokio::pin!(timer, shutdown);
    let (mut stop, guard) = {
        let mut connections = FuturesUnordered::new();
        let (mut next, mut accepting, mut resume, mut armed) = (0_u64, true, None, None);
        let retry = ExponentialBuilder::new().with_min_delay(Duration::from_millis(25)).with_max_delay(Duration::from_secs(1)).without_max_times();
        let mut waits = retry.build();
        let mut claiming = None;
        tokio::pin!(incoming);
        loop {
            let now = Instant::now();
            table.expire(now);
            cleanups.extend(table.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            if !accepting && table.drained() {
                break (Ok(Stop::Closed), None);
            }
            let idle = table.idle_at();
            claiming = if idle.is_some_and(|at| at <= now) { claiming.or_else(|| Some(Box::pin(claim()))) } else { None };
            let wake = table.wake().into_iter().chain(resume).chain(idle.filter(|at| *at > now)).min();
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
                        tracing::warn!(connection = id, error = %Report::new(&error), "lease connection failed");
                    }
                    table.disconnect(id, Instant::now());
                }
                Some(call) = commands.recv() => table.command(call, Instant::now()),
                Some(completion) = cleanups.next() => settled(&mut table, &mut failures, completion, policy.cleanup_timeout, false),
                accepted = incoming.next(), if accepting && resume.is_none() && policy.max_connections.is_none_or(|limit| connections.len() < limit.get()) => match accepted {
                    Some(Ok(stream)) => {
                        let id = next;
                        next = next.wrapping_add(1);
                        waits = retry.build();
                        table.connect(id);
                        connections.push(connections::serve(id, stream, &dispatch, policy));
                    }
                    Some(Err(error)) => match error.kind() {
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
                () = &mut timer, if armed.is_some() => {
                    armed = None;
                    let observed = Instant::now();
                    resume = resume.filter(|at| *at > observed);
                }
                Some(claimed) = OptionFuture::from(claiming.as_mut()) => break match claimed {
                    Ok(guard) => (Ok(Stop::Idle), Some(guard)),
                    Err(error) => (Err(error), None),
                },
            }
        }
    };
    let now = Instant::now();
    table.drain(now);
    let drain = async {
        loop {
            cleanups.extend(table.schedule(policy.cleanup_concurrency.get() - cleanups.len()).into_iter().map(&clean));
            match cleanups.next().await {
                Some(completion) => settled(&mut table, &mut failures, completion, policy.cleanup_timeout, true),
                None => break,
            }
        }
    };
    match policy.shutdown_drain.and_then(|duration| now.checked_add(duration)) {
        Some(until) => tokio::select! {
            biased;
            () = drain => (),
            () = sleep_until(until) => stop = stop.and(Err(LeaseError::Timeout { operation: "cleanup before shutdown", limit: policy.shutdown_drain.unwrap_or_default() })),
        },
        None => drain.await,
    }
    (Outcome { stop, failed_cleanups: failures.into_iter().collect(), remaining: table.snapshot(Instant::now()) }, guard)
}

fn listener_busy(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::OutOfMemory | ErrorKind::TooManyOpenFiles)
        || cfg_select! {
            unix => rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NOBUFS),
            _ => false,
        }
}

fn settled<C: core::error::Error>(table: &mut SharedLeases, failures: &mut BTreeMap<LeaseKey, C>, (key, result): (LeaseKey, Option<Result<(), C>>), timeout: Option<Duration>, draining: bool) {
    let failure = match result {
        Some(Ok(())) => None,
        Some(Err(error)) => {
            let reason = Report::new(&error).to_string();
            failures.insert(key.clone(), error);
            Some(reason)
        }
        None => timeout.map(|timeout| format!("cleanup timed out after {timeout:?}")),
    };
    if let Some(reason) = &failure {
        tracing::warn!(%key, %reason, "lease cleanup failed");
    }
    table.cleaned(key, failure, Instant::now(), draining);
}
