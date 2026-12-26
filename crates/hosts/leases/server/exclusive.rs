use core::{future::ready, num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeMap, error::Report};

use futures::{FutureExt, StreamExt};
use jsonrpsee_types::ErrorCode;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;
use tokio_stream::wrappers::UnboundedReceiverStream;

use super::connection::{Connection, Responder};
use crate::protocol::{self, Method, ReleaseExclusive};
use crate::{Handle, Lease, LeaseError, LeaseKey, LeaseRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Exclusive {
    pub concurrency: NonZero<usize>,
    pub frame_limit: NonZero<usize> = protocol::DEFAULT_FRAME_LIMIT,
    pub max_pending: NonZero<usize> = protocol::DEFAULT_MAX_PENDING,
}

impl Exclusive {
    pub async fn serve<T, R, L, V, E>(
        self,
        stream: T,
        key: &LeaseKey,
        lost: impl Future<Output = LeaseError>,
        decode: impl Fn(&[u8]) -> Result<LeaseRequest<R>, String>,
        acquire: impl AsyncFn(LeaseRequest<R>) -> Result<(L, V), E>,
        release: impl AsyncFn(&mut L) -> Result<(), E>,
    ) -> (Result<(), LeaseError>, Vec<(L, E)>)
    where
        T: AsyncRead + AsyncWrite,
        V: Serialize,
        E: core::error::Error,
    {
        let connection = Connection::new(self.frame_limit, self.max_pending);
        let (acquiring, releasing) = (Semaphore::new(self.concurrency.get()), Semaphore::new(self.concurrency.get()));
        let serve_lease = async |handle: Handle, request: LeaseRequest<R>, call: Responder, mut returns: mpsc::UnboundedReceiver<Responder>| {
            let (cancelled, ttl) = (call.cancelled.clone(), request.ttl_ms.map_or(Duration::MAX, |ttl| Duration::from_millis(ttl.get())));
            let acquired = async {
                let _slot = acquiring.acquire().await;
                acquire(request).await
            };
            let mut resource = match cancelled.run_until_cancelled(acquired).await? {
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
                    () = connection.closed.cancelled() => None,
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
                    Err(error) if connection.closed.is_cancelled() => break Some((resource, error)),
                    Err(_) => (),
                }
            }
        };
        let (schedule_lease, scheduled_leases) = mpsc::unbounded_channel();
        let (mut held, mut next) = (BTreeMap::<Handle, mpsc::UnboundedSender<Responder>>::new(), NonZero::<u64>::MIN);
        let answers = connection.serve(stream, Some(key), |method, params, call| match method {
            Method::Acquire => {
                let (handle, request, (returning, returns)) = (Handle(next), protocol::params(params, &decode)?, mpsc::unbounded_channel());
                schedule_lease.send(serve_lease(handle, request, call, returns)).unwrap_or_default();
                next = next.saturating_add(1);
                held.retain(|_, lease| !lease.is_closed());
                held.insert(handle, returning);
                Ok(())
            }
            Method::Release => {
                let ReleaseExclusive { handle } = protocol::fields(params)?;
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
            connection.closed.cancel();
            served
        };
        let serve_leases = UnboundedReceiverStream::new(scheduled_leases).take_until(connection.closed.cancelled()).buffer_unordered(usize::MAX).filter_map(ready).collect::<Vec<_>>();
        tokio::join!(serving, serve_leases)
    }
}
