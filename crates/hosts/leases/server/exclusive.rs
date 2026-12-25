use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::Either;
use futures::{StreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::timeout;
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
        let (acquiring, releasing, requests) = (Semaphore::new(concurrency.get()), Semaphore::new(concurrency.get()), Requests::default());
        let keep = async |id: Id<'static>, handle: Handle, request: LeaseRequest<R>, cancelled: CancellationToken, answer: oneshot::Sender<_>, returns: mpsc::UnboundedReceiver<oneshot::Sender<_>>| {
            let ttl = request.ttl_ms.map_or(Duration::MAX, |ttl| Duration::from_millis(ttl.get()));
            let acquired = {
                let _slot = cancelled.run_until_cancelled(acquiring.acquire()).await?;
                acquire(request, cancelled.clone()).await
            };
            let (granted, resource) = match acquired {
                Ok((resource, values)) => (protocol::success(&id, &Lease { handle, values }, limit), Some(resource)),
                Err(error) => (Err(failure(handle, Method::Fixture, &error)), None),
            };
            let lifetime = granted.as_ref().map_or(Duration::ZERO, |_| ttl);
            drop(answer.send(granted));
            let mut resource = resource?;
            let ending = stream::once(timeout(lifetime, cancelled.cancelled())).map(|_| None);
            let mut attempts = pin!(stream::select(UnboundedReceiverStream::new(returns).map(Some), ending).take_until(requests.closed.cancelled()));
            loop {
                let attempt = attempts.next().await;
                let _slot = releasing.acquire().await;
                match (release(&mut resource).await, attempt) {
                    (Ok(()), _) => break None,
                    (Err(error), None) => break Some((handle, resource, error)),
                    (Err(error), Some(refuse)) => {
                        let refusal = failure(handle, Method::Release, &error);
                        drop(refuse.map(|refuse| refuse.send(refusal)));
                    }
                }
            }
        };
        let (accepted, accepting) = mpsc::unbounded_channel();
        let (mut held, mut next) = (BTreeMap::<Handle, mpsc::UnboundedSender<_>>::new(), NonZero::<u64>::MIN);
        let (sink, lines) = framed(stream, limit, None).split();
        let answers = requests.answers(lines, (limit, concurrency.saturating_add(max_pending.get()).get()), |method, params, id, cancelled| match method {
            Method::Fixture => {
                let (handle, request) = (Handle(next), protocol::params(params, &decode)?);
                let ((answer, answered), (returning, returns)) = (oneshot::channel(), mpsc::unbounded_channel());
                next = next.saturating_add(1);
                held.retain(|_, lease| !lease.is_closed());
                held.insert(handle, returning);
                accepted.send(keep(id.clone(), handle, request, cancelled.clone(), answer, returns)).unwrap_or_default();
                Ok(Either::Left(async move {
                    let granted = tokio::select! {
                        biased;
                        () = cancelled.cancelled() => None,
                        granted = answered => granted.ok(),
                    };
                    granted.unwrap_or_else(|| Err(protocol::cancelled()))
                }))
            }
            Method::Release => {
                let Return { handle } = protocol::fields(params)?;
                let ((refuse, refused), id) = (oneshot::channel(), id.clone());
                held.get(&handle).and_then(|lease| lease.send(refuse).ok()).ok_or_else(|| protocol::invalid("handle"))?;
                Ok(Either::Right(async move { refused.await.map_or_else(|_| protocol::success(&id, &(), limit), Err) }))
            }
            _ => Err(ErrorCode::MethodNotFound.into()),
        });
        let greeting = Id::Number(0);
        let greeting = stream::once(ready(protocol::response(&greeting, protocol::success(&greeting, key, limit), limit)));
        let serving = async {
            let result = tokio::select! {
                biased;
                served = greeting.chain(answers).forward(sink) => disconnected(served),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failure(handle: Handle, method: Method, error: &impl core::error::Error) -> ErrorObjectOwned {
    let report = Report::new(error);
    tracing::warn!(%handle, method = <&str>::from(method), error = %report, "lease operation failed");
    protocol::internal(report)
}
