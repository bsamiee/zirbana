use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::nonpoison::Mutex;

use futures::future::Either;
use futures::{StreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{Instant, sleep_until};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;

use super::connections::{Requests, disconnected, framed};
use crate::client::{Handle, Lease, LeaseRequest, Return};
use crate::protocol::{self, Method};
use crate::{LeaseError, LeaseKey};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Exclusive {
    pub concurrency: NonZero<usize>,
    pub frame_limit: NonZero<usize> = protocol::FRAME_LIMIT,
    pub max_pending: NonZero<usize> = protocol::PENDING,
}

#[derive(Debug)]
pub struct ExclusiveOutcome<L, E> {
    pub result: Result<(), LeaseError>,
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
        T: AsyncRead + AsyncWrite,
        V: Serialize,
        E: core::error::Error,
    {
        let Self { concurrency, frame_limit: limit, max_pending } = self;
        let (slots, requests) = (Semaphore::new(concurrency.get()), Requests::default());
        let leases = Mutex::new(BTreeMap::<Handle, Option<L>>::new());
        let (ending, endings) = mpsc::unbounded_channel::<(Handle, Instant)>();
        let mut next = NonZero::<u64>::MIN;
        let give = async |id: Id<'static>, handle: Handle, request: LeaseRequest<R>, cancelled: CancellationToken| {
            let _slot = cancelled.run_until_cancelled(slots.acquire()).await.ok_or_else(revocation)?;
            let ttl = request.ttl_ms;
            let acquired = acquire(request, cancelled.clone()).await;
            let (resource, values) = acquired.map_err(|error| if cancelled.is_cancelled() { revocation() } else { failure(handle, &error) })?;
            leases.lock().insert(handle, Some(resource));
            let answer = if cancelled.is_cancelled() { Err(revocation()) } else { protocol::success(&id, &Lease { handle, values }, limit) };
            let lifetime = if answer.is_ok() { ttl.map(|ttl| Duration::from_millis(ttl.get())) } else { Some(Duration::ZERO) };
            lifetime.into_iter().for_each(|lifetime| ending.send((handle, Instant::now() + lifetime)).unwrap_or_default());
            answer
        };
        let take = async |handle: Handle| {
            let held = leases.lock().get_mut(&handle).ok_or_else(|| protocol::invalid("handle"))?.take();
            let mut resource = held.ok_or(ErrorCode::ServerIsBusy)?;
            let _slot = slots.acquire().await;
            let released = release(&mut resource).await.map_err(|error| failure(handle, &error));
            match released {
                Ok(()) => leases.lock().remove(&handle),
                Err(_) => leases.lock().insert(handle, Some(resource)),
            };
            released
        };
        let expiring = UnboundedReceiverStream::new(endings).take_until(requests.closed.cancelled()).for_each_concurrent(None, async |(handle, at)| {
            if requests.closed.run_until_cancelled(sleep_until(at)).await.is_some() {
                drop(take(handle).await);
            }
        });
        let (sink, lines) = framed(stream, limit, None).split();
        let answers = requests.answers(lines, (limit, concurrency.saturating_add(max_pending.get()).get()), |method, params, id, cancelled| match method {
            Method::Fixture => {
                let (id, handle, request) = (id.clone(), Handle(next), protocol::params(params, &decode)?);
                next = next.saturating_add(1);
                Ok(Either::Left(give(id, handle, request, cancelled)))
            }
            Method::Release => {
                let (id, Return { handle }) = (id.clone(), protocol::fields(params)?);
                let taken = take(handle);
                Ok(Either::Right(async move { taken.await.and_then(|()| protocol::success(&id, &(), limit)) }))
            }
            _ => Err(ErrorCode::MethodNotFound.into()),
        });
        let mut answers = pin!(stream::once(ready(protocol::response(&Id::Number(0), protocol::success(&Id::Number(0), key, limit), limit))).chain(answers));
        let serving = async {
            let result = tokio::select! {
                biased;
                served = answers.as_mut().forward(sink) => disconnected(served),
                error = lost => Err(LeaseError::LeaseLost(Box::new(error))),
            };
            requests.closed.cancel();
            answers.for_each(async |_| ()).await;
            result
        };
        let (result, ()) = tokio::join!(serving, expiring);
        let remaining = core::mem::take(&mut *leases.lock());
        let unreleased = stream::iter(remaining.into_iter().filter_map(|(handle, resource)| Some((handle, resource?))))
            .map(async |(handle, mut resource)| release(&mut resource).await.err().map(|error| (handle, resource, error)))
            .buffered(concurrency.get())
            .filter_map(ready)
            .collect()
            .await;
        ExclusiveOutcome { result, unreleased }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failure(handle: Handle, error: &impl core::error::Error) -> ErrorObjectOwned {
    let report = Report::new(error);
    tracing::warn!(%handle, error = %report, "lease operation failed");
    protocol::internal(report)
}

fn revocation() -> ErrorObjectOwned { ErrorObjectOwned::owned(-32800, "Request cancelled", None::<()>) }
