use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};
use std::error::Report;
use std::io::ErrorKind;

use bytes::Bytes;
use futures::StreamExt;
use futures::future::Either;
use futures::stream::{self, FuturesUnordered};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use crate::wire::{self, Channel, Incoming, Method, Step, refusal};
use crate::{Label, SessionError};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Handle(NonZero<u64>);

impl core::fmt::Display for Handle {
    fn fmt(&self, output: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { self.0.fmt(output) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    Own,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Acquisition<R> {
    pub request: R,
    #[serde(default)]
    pub instance: Isolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<NonZero<u64>>,
}

impl<R> Acquisition<R> {
    #[must_use]
    pub const fn shared(request: R) -> Self { Self { request, instance: Isolation::Shared, ttl_ms: None } }

    #[must_use]
    pub const fn own(request: R) -> Self { Self { request, instance: Isolation::Own, ttl_ms: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Binding<V> {
    pub handle: Handle,
    pub values: V,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Release {
    handle: Handle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel<'line> {
    #[serde(borrow)]
    id: Id<'line>,
}

// --- [CLIENT] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Client<T> {
    channel: Channel<T>,
    label: Label,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    pub async fn attach(stream: T) -> Result<Self, SessionError> { Self::attach_with_limit(stream, wire::FRAME_LIMIT).await }

    pub async fn attach_with_limit(stream: T, limit: NonZero<usize>) -> Result<Self, SessionError> {
        let mut channel = Channel::new(stream, limit, 1);
        let label = channel.answer(&Id::Number(0)).await?;
        Ok(Self { channel, label })
    }

    #[must_use]
    pub const fn label(&self) -> &Label { &self.label }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, request: &Acquisition<R>) -> Result<Binding<V>, SessionError> { self.channel.call(Method::Fixture, Some(request)).await }

    pub async fn release(&mut self, handle: Handle) -> Result<(), SessionError> { self.channel.call(Method::Release, Some(&Release { handle })).await }

    pub async fn acquire_all<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = Acquisition<R>>) -> Vec<Result<Binding<V>, SessionError>> {
        let mut requests = requests.into_iter();
        let mut awaiting = BTreeMap::new();
        let mut ordered = Vec::new();
        let failure = loop {
            while awaiting.len() < wire::PENDING.get() {
                match requests.next() {
                    Some(request) => {
                        let position = ordered.len();
                        ordered.push(match self.channel.request(Method::Fixture, Some(&request)) {
                            Ok((id, frame)) => {
                                self.channel.queue(frame);
                                awaiting.insert(id, position);
                                None
                            }
                            Err(error) => Some(Err(error)),
                        });
                    }
                    None => break,
                }
            }
            if awaiting.is_empty() {
                break None;
            }
            let response = match self.channel.step(true).await {
                Ok(Step::Received(Ok(line))) => wire::answer(&line),
                Ok(Step::Received(Err(error))) | Err(error) => Err(error),
                Ok(Step::Closed) => Err(SessionError::Closed),
                Ok(Step::Flushed) => continue,
            };
            match response {
                Ok((id, reply)) => match awaiting.remove(&id).and_then(|index| ordered.get_mut(index)) {
                    Some(slot) => *slot = Some(reply),
                    None =>
                        break Some(match (id, reply) {
                            (Id::Null, Err(error)) => error,
                            _ => SessionError::Unexpected,
                        }),
                },
                Err(error) => break Some(error),
            }
        };
        let mut failure = failure.into_iter();
        ordered.into_iter().map(|result| result.unwrap_or_else(|| Err(failure.next().unwrap_or(SessionError::Closed)))).chain(requests.map(|_| Err(SessionError::Closed))).collect()
    }

    #[must_use]
    pub fn into_inner(self) -> T { self.channel.into_inner() }
}

// --- [RELAY] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Relay {
    pub concurrency: NonZero<usize>,
    pub frame_limit: NonZero<usize> = wire::FRAME_LIMIT,
    pub max_pending: NonZero<usize> = wire::PENDING,
}

#[derive(Debug)]
pub struct Outcome<L, E> {
    pub result: Result<(), SessionError>,
    pub failed_requests: Vec<(Id<'static>, E)>,
    pub unreleased: Vec<(Handle, L, E)>,
}

enum Job<R, L> {
    Acquire { id: Id<'static>, handle: Handle, request: Acquisition<R>, cancel: CancellationToken },
    Release { id: Option<Id<'static>>, handle: Handle, resource: L },
}

enum Completed<L, V, E> {
    Acquired { id: Id<'static>, handle: Handle, ttl: Option<Duration>, result: Option<Result<(L, V), E>> },
    Released { id: Option<Id<'static>>, handle: Handle, resource: L, result: Result<(), E> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Closing,
    Aborted,
}

enum Allocation<L> {
    Live { resource: L, expires: Option<Instant> },
    Releasing,
}

struct Allocations<R, L> {
    resources: BTreeMap<Handle, Allocation<L>>,
    requests: BTreeMap<Id<'static>, Option<CancellationToken>>,
    jobs: VecDeque<Job<R, L>>,
    next: Option<NonZero<u64>>,
    cancelled: CancellationToken,
}

impl Relay {
    pub async fn run<T, R, L, V, E>(
        self,
        stream: T,
        label: &Label,
        lost: impl Future<Output = SessionError>,
        acquire: impl AsyncFn(Acquisition<R>) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> Outcome<L, E>
    where
        T: AsyncRead + AsyncWrite + Unpin,
        R: DeserializeOwned,
        V: Serialize,
        E: core::error::Error,
    {
        self.run_with(stream, label, lost, |bytes| wire::decode(bytes).map_err(wire::field_path), acquire, release).await
    }

    pub async fn run_with<T, R, L, V, E>(
        self,
        stream: T,
        label: &Label,
        lost: impl Future<Output = SessionError>,
        decode: impl Fn(&[u8]) -> Result<Acquisition<R>, String>,
        acquire: impl AsyncFn(Acquisition<R>) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> Outcome<L, E>
    where
        T: AsyncRead + AsyncWrite + Unpin,
        V: Serialize,
        E: core::error::Error,
    {
        self.run_cancellable(stream, label, lost, decode, async |request, _| acquire(request).await, release).await
    }

    pub async fn run_cancellable<T, R, L, V, E>(
        self,
        stream: T,
        label: &Label,
        lost: impl Future<Output = SessionError>,
        decode: impl Fn(&[u8]) -> Result<Acquisition<R>, String>,
        acquire: impl AsyncFn(Acquisition<R>, CancellationToken) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> Outcome<L, E>
    where
        T: AsyncRead + AsyncWrite + Unpin,
        V: Serialize,
        E: core::error::Error,
    {
        let mut channel = Channel::new(stream, self.frame_limit, 0);
        tokio::pin!(lost);
        let greeting = async {
            channel.queue(wire::response(&Id::Number(0), label, self.frame_limit)?);
            channel.step(false).await.map(|_| ())
        };
        let greeted = tokio::select! {
            biased;
            result = greeting => result,
            error = &mut lost => Err(SessionError::LeaseLost(Box::new(error))),
        };
        if let Err(error) = greeted {
            return Outcome { result: Err(error), failed_requests: Vec::new(), unreleased: Vec::new() };
        }

        let mut phase = Phase::Open;
        let mut outcome = Ok(());
        let mut failed_requests = Vec::new();
        let mut slots = Allocations::new();
        let mut work = FuturesUnordered::new();
        loop {
            while work.len() < self.concurrency.get() {
                match slots.jobs.pop_front() {
                    Some(Job::Acquire { id, handle, request, cancel }) => {
                        let acquire = &acquire;
                        work.push(Either::Left(async move {
                            let ttl = request.ttl_ms.map(|ms| Duration::from_millis(ms.get()));
                            let result = if cancel.is_cancelled() { None } else { Some(acquire(request, cancel).await) };
                            Completed::Acquired { id, handle, ttl, result }
                        }));
                    }
                    Some(Job::Release { id, handle, mut resource }) => {
                        let release = &release;
                        work.push(Either::Right(async move {
                            let result = release(&mut resource).await;
                            Completed::Released { id, handle, resource, result }
                        }));
                    }
                    None => break,
                }
            }
            let reading = phase == Phase::Open && channel.pending() < self.max_pending.get();
            let flushing = phase == Phase::Closing && work.is_empty();
            let expiry = slots.expiry();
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
                        Ok(Step::Received(frame)) => ControlFlow::Continue(slots.receive(frame, &decode, self)),
                        Err(error) => ControlFlow::Continue(Err(error)),
                    },
                    Some(completed) = work.next() => ControlFlow::Continue(slots.completed(completed, phase, self.frame_limit, &mut failed_requests)),
                    () = async {
                        match expiry {
                            Some(at) => sleep_until(at).await,
                            None => core::future::pending().await,
                        }
                    }, if phase == Phase::Open => {
                        slots.expire(Instant::now());
                        ControlFlow::Continue(Ok(None))
                    },
                    else => ControlFlow::Break(()),
                }
            };
            let reply = tokio::select! {
                biased;
                error = &mut lost, if live => Err(SessionError::LeaseLost(Box::new(error))),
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
                    slots.cancelled.cancel();
                    outcome = match error {
                        SessionError::Io(source) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => Ok(()),
                        other => Err(other),
                    };
                }
            }
        }
        let remaining = slots.resources.into_iter().filter_map(|(handle, slot)| match slot {
            Allocation::Live { resource, .. } => Some((handle, resource)),
            Allocation::Releasing => None,
        });
        let unreleased = stream::iter(remaining)
            .map(async |(handle, mut resource)| release(&mut resource).await.err().map(|error| (handle, resource, error)))
            .buffer_unordered(self.concurrency.get())
            .filter_map(core::future::ready)
            .collect()
            .await;
        Outcome { result: outcome, failed_requests, unreleased }
    }
}

impl<R, L> Allocations<R, L> {
    fn new() -> Self { Self { resources: BTreeMap::new(), requests: BTreeMap::new(), jobs: VecDeque::new(), next: Some(NonZero::<u64>::MIN), cancelled: CancellationToken::new() } }

    fn receive(&mut self, frame: Result<String, SessionError>, decode: impl Fn(&[u8]) -> Result<Acquisition<R>, String>, relay: Relay) -> Result<Option<Bytes>, SessionError> {
        let frame = match frame {
            Ok(line) => line,
            Err(error) => return refusal(&Id::Null, &wire::parse_refusal(&error), relay.frame_limit).map(Some),
        };
        match wire::incoming(&frame) {
            Err((id, error)) => refusal(&id, &error, relay.frame_limit).map(Some),
            Ok(Incoming::Notification(notification)) => {
                if Method::parse(&notification.method) == Some(Method::Cancel)
                    && let Some(raw) = notification.params
                    && let Ok(Cancel { id }) = wire::decode(raw.get().as_bytes())
                    && let Some(Some(token)) = self.requests.get(&id)
                {
                    token.cancel();
                }
                Ok(None)
            }
            Ok(Incoming::Request(request)) => {
                let id = request.id.into_owned();
                let params = request.params.as_deref();
                let duplicate = self.requests.contains_key(&id);
                let admitted = match Method::parse(&request.method) {
                    _ if duplicate => Err(ErrorCode::InvalidRequest.into()),
                    Some(Method::Fixture) if self.jobs.len() >= relay.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                    Some(Method::Fixture) => wire::params(params, decode).and_then(|requested| {
                        requested.ttl_ms.map(|ms| Instant::now().checked_add(Duration::from_millis(ms.get())).ok_or_else(|| wire::invalid("ttl_ms"))).transpose()?;
                        let handle = self.next.ok_or_else(|| wire::internal("no fixture handles remain"))?;
                        self.next = handle.checked_add(1);
                        let cancel = self.cancelled.child_token();
                        self.requests.insert(id.clone(), Some(cancel.clone()));
                        self.jobs.push_back(Job::Acquire { id: id.clone(), handle: Handle(handle), request: requested, cancel });
                        Ok(())
                    }),
                    Some(Method::Release) if self.jobs.iter().take_while(|job| matches!(job, Job::Release { .. })).count() >= relay.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                    Some(Method::Release) =>
                        wire::params(params, |bytes| wire::decode::<Release>(bytes).map_err(wire::field_path)).and_then(|Release { handle }| self.enqueue_release(handle, Some(id.clone()))),
                    _ => Err(ErrorCode::MethodNotFound.into()),
                };
                match admitted {
                    Ok(()) => Ok(None),
                    Err(error) if duplicate => refusal(&Id::Null, &error, relay.frame_limit).map(Some),
                    Err(error) => refusal(&id, &error, relay.frame_limit).map(Some),
                }
            }
        }
    }

    fn completed<V: Serialize, E: core::error::Error>(
        &mut self,
        completed: Completed<L, V, E>,
        phase: Phase,
        limit: NonZero<usize>,
        failed_requests: &mut Vec<(Id<'static>, E)>,
    ) -> Result<Option<Bytes>, SessionError> {
        match completed {
            Completed::Acquired { id, handle, ttl, result } => {
                let cancelled = self.requests.remove(&id).flatten().is_some_and(|token| token.is_cancelled());
                match result {
                    Some(Ok((resource, values))) => {
                        let admitted = match (phase, cancelled) {
                            (Phase::Aborted, _) | (_, true) => Err(cancelled_reply()),
                            _ => ttl
                                .map(|ttl| Instant::now().checked_add(ttl).ok_or_else(|| wire::invalid("ttl_ms")))
                                .transpose()
                                .and_then(|expires| wire::success(&id, &Binding { handle, values }, limit).map(|frame| (frame, expires))),
                        };
                        match admitted {
                            Ok((frame, expires)) => {
                                self.resources.insert(handle, Allocation::Live { resource, expires });
                                Ok(Some(frame))
                            }
                            Err(error) => {
                                self.resources.insert(handle, Allocation::Releasing);
                                self.jobs.push_front(Job::Release { id: None, handle, resource });
                                match phase {
                                    Phase::Aborted => Ok(None),
                                    Phase::Open | Phase::Closing => refusal(&id, &error, limit).map(Some),
                                }
                            }
                        }
                    }
                    Some(Err(error)) if !cancelled => failed_reply(id, handle, error, phase, limit, failed_requests),
                    Some(Err(_)) | None if phase == Phase::Aborted => Ok(None),
                    Some(Err(_)) | None => refusal(&id, &cancelled_reply(), limit).map(Some),
                }
            }
            Completed::Released { id, handle, resource, result } => {
                if let Some(id) = &id {
                    self.requests.remove(id);
                }
                match result {
                    Ok(()) => {
                        self.resources.remove(&handle);
                        id.filter(|_| phase != Phase::Aborted).map(|id| wire::response(&id, &(), limit)).transpose()
                    }
                    Err(error) => {
                        self.resources.insert(handle, Allocation::Live { resource, expires: None });
                        match id {
                            Some(id) => failed_reply(id, handle, error, phase, limit, failed_requests),
                            None => {
                                tracing::warn!(%handle, error = %Report::new(&error), "fixture operation failed");
                                Ok(None)
                            }
                        }
                    }
                }
            }
        }
    }

    fn enqueue_release(&mut self, handle: Handle, id: Option<Id<'static>>) -> Result<(), ErrorObjectOwned> {
        match self.resources.get_mut(&handle) {
            Some(slot @ Allocation::Live { .. }) => match core::mem::replace(slot, Allocation::Releasing) {
                Allocation::Live { resource, .. } => {
                    if let Some(id) = &id {
                        self.requests.insert(id.clone(), None);
                    }
                    self.jobs.push_front(Job::Release { id, handle, resource });
                    Ok(())
                }
                Allocation::Releasing => Err(ErrorCode::ServerIsBusy.into()),
            },
            Some(Allocation::Releasing) => Err(ErrorCode::ServerIsBusy.into()),
            None => Err(wire::invalid("handle")),
        }
    }

    fn expiry(&self) -> Option<Instant> { self.resources.values().filter_map(Allocation::expires).min() }

    fn expire(&mut self, now: Instant) {
        self.jobs.extend(self.resources.iter_mut().filter_map(|(&handle, allocation)| match allocation.expires() {
            Some(at) if at <= now => match core::mem::replace(allocation, Allocation::Releasing) {
                Allocation::Live { resource, .. } => Some(Job::Release { id: None, handle, resource }),
                Allocation::Releasing => None,
            },
            _ => None,
        }));
    }
}

impl<L> Allocation<L> {
    const fn expires(&self) -> Option<Instant> {
        match self {
            Self::Live { expires, .. } => *expires,
            Self::Releasing => None,
        }
    }
}

fn failed_reply<E: core::error::Error>(
    id: Id<'static>,
    handle: Handle,
    error: E,
    phase: Phase,
    limit: NonZero<usize>,
    failed_requests: &mut Vec<(Id<'static>, E)>,
) -> Result<Option<Bytes>, SessionError> {
    let report = Report::new(&error);
    tracing::warn!(%handle, error = %report, "fixture operation failed");
    let frame = (phase != Phase::Aborted).then(|| refusal(&id, &wire::internal(report), limit)).transpose();
    failed_requests.push((id, error));
    frame
}

fn cancelled_reply() -> ErrorObjectOwned { ErrorObjectOwned::owned(-32800, "Request cancelled", None::<()>) }
