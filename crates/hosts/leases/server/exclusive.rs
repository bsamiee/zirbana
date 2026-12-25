use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::{FutureExt, StreamExt};
use jsonrpsee_types::ErrorCode;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;

use super::connections::{Call, Requests};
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

impl Exclusive {
    pub async fn serve<T, R, L, V, E>(
        self,
        stream: T,
        key: &LeaseKey,
        lost: impl Future<Output = LeaseError>,
        decode: impl Fn(&[u8]) -> Result<LeaseRequest<R>, String>,
        acquire: impl AsyncFn(LeaseRequest<R>, CancellationToken) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> (Result<(), LeaseError>, Vec<(L, E)>)
    where
        T: AsyncRead + AsyncWrite,
        V: Serialize,
        E: core::error::Error,
    {
        let requests = Requests::new(self.frame_limit, self.max_pending, true);
        let (acquiring, releasing) = (Semaphore::new(self.concurrency.get()), Semaphore::new(self.concurrency.get()));
        let keep = async |handle: Handle, request: LeaseRequest<R>, call: Call, mut returns: mpsc::UnboundedReceiver<Call>| {
            let (cancelled, ttl) = (call.cancelled.clone(), request.ttl_ms.map_or(Duration::MAX, |ttl| Duration::from_millis(ttl.get())));
            let acquired = {
                let _slot = cancelled.run_until_cancelled(acquiring.acquire()).await?;
                acquire(request, cancelled.clone()).await
            };
            let mut resource = match acquired {
                Ok((resource, values)) => {
                    call.answer(Ok(&Lease { handle, values }));
                    resource
                }
                Err(error) => {
                    call.answer(Err::<&(), _>(protocol::internal(Report::new(error))));
                    return None;
                }
            };
            let mut ended = pin!(timeout(ttl, cancelled.cancelled()).fuse());
            loop {
                let returned = tokio::select! {
                    biased;
                    returned @ Some(_) = returns.recv() => returned,
                    () = requests.closed.cancelled() => None,
                    _ = &mut ended => None,
                };
                let released = {
                    let _slot = releasing.acquire().await;
                    release(&mut resource).await
                };
                if let Some(asked) = returned {
                    asked.answer(released.as_ref().map_err(|error| protocol::internal(Report::new(error))));
                }
                match released {
                    Ok(()) => break None,
                    Err(error) if requests.closed.is_cancelled() => break Some((resource, error)),
                    Err(_) => (),
                }
            }
        };
        let (accepted, accepting) = mpsc::unbounded_channel();
        let (mut held, mut next) = (BTreeMap::<Handle, mpsc::UnboundedSender<Call>>::new(), NonZero::<u64>::MIN);
        let answers = requests.serve(stream, Some(key), |method, params, call| match method {
            Method::Fixture => {
                let (handle, request, (returning, returns)) = (Handle(next), protocol::params(params, &decode)?, mpsc::unbounded_channel());
                accepted.send(keep(handle, request, call, returns)).unwrap_or_default();
                next = next.saturating_add(1);
                held.retain(|_, lease| !lease.is_closed());
                held.insert(handle, returning);
                Ok(())
            }
            Method::Release => {
                let Return { handle } = protocol::fields(params)?;
                held.get(&handle).and_then(|lease| lease.send(call).ok()).ok_or_else(|| protocol::invalid("handle"))
            }
            _ => Err(ErrorCode::MethodNotFound.into()),
        });
        let serving = async {
            let served = tokio::select! {
                biased;
                served = answers => served,
                error = lost => Err(LeaseError::LeaseLost(Box::new(error))),
            };
            requests.closed.cancel();
            served
        };
        let keeping = UnboundedReceiverStream::new(accepting).take_until(requests.closed.cancelled()).buffer_unordered(usize::MAX).filter_map(ready).collect::<Vec<_>>();
        tokio::join!(serving, keeping)
    }
}
