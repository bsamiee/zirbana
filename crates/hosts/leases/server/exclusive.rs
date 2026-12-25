use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::Either;
use futures::{FutureExt, StreamExt};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::timeout;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;

use super::connections::{Call, Requests};
use crate::client::{Handle, Lease, LeaseRequest, Return};
use crate::protocol::{self, Method};
use crate::{LeaseError, LeaseKey};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVER]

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
        let requests = Requests::new(self.frame_limit, self.max_pending, true);
        let slots = || Semaphore::new(self.concurrency.get());
        let provider = Provider { acquire, release, acquiring: slots(), releasing: slots(), closed: &requests.closed };
        let (accepted, accepting) = mpsc::unbounded_channel();
        let (mut held, mut next) = (BTreeMap::<Handle, mpsc::UnboundedSender<_>>::new(), NonZero::<u64>::MIN);
        let answers = requests.serve(stream, None, Some(key), |method, params, call| match method {
            Method::Fixture => {
                let (handle, request) = (Handle(next), protocol::params(params, &decode)?);
                let ((answer, answered), (returning, returns), cancelled) = (oneshot::channel(), mpsc::unbounded_channel(), call.cancelled.clone());
                next = next.saturating_add(1);
                held.retain(|_, lease| !lease.is_closed());
                held.insert(handle, returning);
                accepted.send(provider.keep(Allocation { handle, request, call, answer, returns })).unwrap_or_default();
                Ok(Either::Left(async move {
                    tokio::select! {
                        biased;
                        () = cancelled.cancelled() => Err(protocol::cancelled()),
                        granted = answered => granted.map_err(|_| protocol::cancelled()).flatten(),
                    }
                }))
            }
            Method::Release => {
                let Return { handle } = protocol::fields(params)?;
                let (refuse, refused) = oneshot::channel();
                held.get(&handle).and_then(|lease| lease.send(refuse).ok()).ok_or_else(|| protocol::invalid("handle"))?;
                Ok(Either::Right(async move { refused.await.map_or_else(|_| call.success(&()), Err) }))
            }
            _ => Err(ErrorCode::MethodNotFound.into()),
        });
        let serving = async {
            let result = tokio::select! {
                biased;
                served = answers => served,
                error = lost => Err(LeaseError::LeaseLost(Box::new(error))),
            };
            requests.closed.cancel();
            result
        };
        let keeping = UnboundedReceiverStream::new(accepting).take_until(requests.closed.cancelled()).buffer_unordered(usize::MAX).filter_map(ready).collect::<Vec<_>>();
        let (result, mut unreleased) = tokio::join!(serving, keeping);
        unreleased.sort_by_key(|&(handle, ..)| handle);
        ExclusiveOutcome { result, unreleased }
    }
}

// --- [ALLOCATIONS]

struct Allocation<R> {
    handle: Handle,
    request: LeaseRequest<R>,
    call: Call,
    answer: oneshot::Sender<Result<String, ErrorObjectOwned>>,
    returns: mpsc::UnboundedReceiver<oneshot::Sender<ErrorObjectOwned>>,
}

struct Provider<'server, A, D> {
    acquire: A,
    release: D,
    acquiring: Semaphore,
    releasing: Semaphore,
    closed: &'server CancellationToken,
}

impl<A, D> Provider<'_, A, D> {
    async fn keep<R, L, V, E>(&self, Allocation { handle, request, call, answer, mut returns }: Allocation<R>) -> Option<(Handle, L, E)>
    where
        A: AsyncFn(LeaseRequest<R>, CancellationToken) -> Result<(L, V), E>,
        D: AsyncFn(&mut L) -> Result<(), E>,
        V: Serialize,
        E: core::error::Error,
    {
        let ttl = request.ttl_ms.map_or(Duration::MAX, |ttl| Duration::from_millis(ttl.get()));
        let acquired = {
            let _slot = call.cancelled.run_until_cancelled(self.acquiring.acquire()).await?;
            (self.acquire)(request, call.cancelled.clone()).await
        };
        let (granted, resource) = match acquired {
            Ok((resource, values)) => (call.success(&Lease { handle, values }), Some(resource)),
            Err(error) => (Err(failure(handle, Method::Fixture, &error)), None),
        };
        let lifetime = granted.as_ref().map_or(Duration::ZERO, |_| ttl);
        drop(answer.send(granted));
        let mut resource = resource?;
        let mut ended = pin!(timeout(lifetime, call.cancelled.cancelled()).fuse());
        loop {
            let (refuse, closed) = tokio::select! {
                biased;
                Some(refuse) = returns.recv() => (Some(refuse), false),
                () = self.closed.cancelled() => (None, true),
                _ = &mut ended => (None, false),
            };
            let released = {
                let _slot = self.releasing.acquire().await;
                (self.release)(&mut resource).await
            };
            match released {
                Ok(()) => break None,
                Err(error) if closed => break Some((handle, resource, error)),
                Err(error) => {
                    let refusal = failure(handle, Method::Release, &error);
                    drop(refuse.map(|refuse| refuse.send(refusal)));
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failure(handle: Handle, method: Method, error: &impl core::error::Error) -> ErrorObjectOwned {
    let report = Report::new(error);
    tracing::warn!(%handle, method = <&str>::from(method), error = %report, "lease operation failed");
    protocol::internal(report)
}
