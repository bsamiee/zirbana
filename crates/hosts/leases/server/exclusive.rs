use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::ErrorKind;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::{self, FuturesUnordered};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use crate::client::{Cancel, Handle, Lease, LeaseRequest, Return};
use crate::protocol::{self, Channel, Incoming, Method, Step};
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
        T: AsyncRead + AsyncWrite + Unpin,
        V: Serialize,
        E: core::error::Error,
    {
        let mut channel = Channel::new(stream, self.frame_limit, 0);
        let most = self.concurrency.saturating_add(self.max_pending.get()).get();
        let (slots, cancelled) = (Semaphore::new(self.concurrency.get()), CancellationToken::new());
        let (mut acquiring, mut releasing) = (FuturesUnordered::new(), FuturesUnordered::new());
        let (mut leases, mut requests, mut next) = (BTreeMap::<_, Option<(L, Option<Instant>)>>::new(), BTreeMap::<_, Option<CancellationToken>>::new(), Handle(NonZero::<u64>::MIN));
        let allocate = |id: Id<'static>, handle: Handle, request: LeaseRequest<R>, cancel: CancellationToken| {
            let (acquire, slots) = (&acquire, &slots);
            async move {
                let ttl = request.ttl_ms;
                let slot = cancel.run_until_cancelled(slots.acquire()).await;
                let result = match slot {
                    Some(_held) => Some(acquire(request, cancel).await),
                    None => None,
                };
                (id, handle, ttl, result)
            }
        };
        let free = |id: Option<Id<'static>>, handle: Handle, mut resource: L| {
            let (release, slots) = (&release, &slots);
            async move {
                let _held = slots.acquire().await;
                let result = release(&mut resource).await;
                (id, handle, resource, result)
            }
        };
        let conversation = async {
            channel.reply(&Id::Number(0), key)?;
            let mut open = true;
            while open || channel.has_output() || !acquiring.is_empty() || !releasing.is_empty() {
                let expiry = leases.values().flatten().filter_map(|(_, expires)| *expires).min().filter(|_| open);
                tokio::select! {
                    step = channel.step(open && !channel.is_congested()), if open || channel.has_output() => match step? {
                        Step::Flushed => (),
                        Step::Closed => open = false,
                        Step::Received(frame) => match protocol::incoming(&frame) {
                            Err((id, refused)) => channel.refuse(&id, &refused)?,
                            Ok(Incoming { id: None, method, params, .. }) => {
                                if method.parse() == Ok(Method::Cancel)
                                    && let Ok(Cancel { id }) = protocol::fields(params)
                                    && let Some(Some(token)) = requests.get(&id)
                                {
                                    token.cancel();
                                }
                            }
                            Ok(Incoming { id: Some(id), .. }) if id == Id::Null || requests.contains_key(&id) => channel.refuse(&Id::Null, &ErrorCode::InvalidRequest.into())?,
                            Ok(Incoming { id: Some(id), method, params, .. }) => {
                                let id = id.into_owned();
                                let admitted = match method.parse() {
                                    Ok(Method::Fixture) if acquiring.len() < most => protocol::params(params, &decode).map(|request| {
                                        let cancel = cancelled.child_token();
                                        requests.insert(id.clone(), Some(cancel.clone()));
                                        acquiring.push(allocate(id.clone(), next, request, cancel));
                                        next = Handle(next.0.saturating_add(1));
                                    }),
                                    Ok(Method::Release) if releasing.len() < most => protocol::fields(params).and_then(|Return { handle }| {
                                        let lease = leases.get_mut(&handle).ok_or_else(|| protocol::invalid("handle"))?;
                                        let (resource, _) = Option::take(lease).ok_or(ErrorCode::ServerIsBusy)?;
                                        requests.insert(id.clone(), None);
                                        releasing.push(free(Some(id.clone()), handle, resource));
                                        Ok(())
                                    }),
                                    Ok(Method::Fixture | Method::Release) => Err(ErrorCode::ServerIsBusy.into()),
                                    _ => Err(ErrorCode::MethodNotFound.into()),
                                };
                                if let Err(refused) = admitted {
                                    channel.refuse(&id, &refused)?;
                                }
                            }
                        },
                    },
                    Some((id, handle, ttl, result)) = acquiring.next() => {
                        let revoked = requests.remove(&id).flatten().is_some_and(|token| token.is_cancelled());
                        match result {
                            Some(Ok((resource, values))) => {
                                leases.insert(handle, Some((resource, ttl.map(expires_after))));
                                let accepted = if revoked { channel.refuse(&id, &revocation()).map(|()| false) } else { channel.reply(&id, &Lease { handle, values }) }?;
                                if !accepted && let Some(Some((unwanted, _))) = leases.insert(handle, None) {
                                    releasing.push(free(None, handle, unwanted));
                                }
                            }
                            Some(Err(error)) if !revoked => channel.refuse(&id, &failure(handle, &error))?,
                            Some(Err(_)) | None => channel.refuse(&id, &revocation())?,
                        }
                    }
                    Some((id, handle, resource, result)) = releasing.next() => {
                        let refused = result.map_err(|error| failure(handle, &error)).err();
                        match refused {
                            None => leases.remove(&handle),
                            Some(_) => leases.insert(handle, Some((resource, None))),
                        };
                        if let Some(id) = id {
                            requests.remove(&id);
                            match refused {
                                None => drop(channel.reply(&id, &())?),
                                Some(refused) => channel.refuse(&id, &refused)?,
                            }
                        }
                    }
                    Some(()) = OptionFuture::from(expiry.map(sleep_until)) => {
                        let now = Instant::now();
                        releasing.extend(leases.iter_mut().filter_map(|(&handle, lease)| {
                            let (resource, _) = lease.take_if(|(_, expires)| expires.is_some_and(|at| at <= now))?;
                            Some(free(None, handle, resource))
                        }));
                    }
                }
            }
            Ok(())
        };
        let result = tokio::select! {
            biased;
            ended = conversation => match ended {
                Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => Ok(()),
                ended => ended,
            },
            error = lost => Err(LeaseError::LeaseLost(Box::new(error))),
        };
        cancelled.cancel();
        let (acquired, released) = tokio::join!(acquiring.collect::<Vec<_>>(), releasing.collect::<Vec<_>>());
        leases.extend(acquired.into_iter().filter_map(|(_, handle, _, acquired)| Some((handle, Some((acquired?.ok()?.0, None))))));
        leases.extend(released.into_iter().filter_map(|(_, handle, resource, freed)| freed.err().map(|_| (handle, Some((resource, None))))));
        let unreleased = stream::iter(leases.into_iter().filter_map(|(handle, lease)| Some((handle, lease?.0))))
            .map(async |(handle, mut resource)| release(&mut resource).await.err().map(|error| (handle, resource, error)))
            .buffered(self.concurrency.get())
            .filter_map(ready)
            .collect()
            .await;
        ExclusiveOutcome { result, unreleased }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn expires_after(ttl: NonZero<u64>) -> Instant { Instant::now() + Duration::from_millis(ttl.get()) }

fn failure(handle: Handle, error: &impl core::error::Error) -> ErrorObjectOwned {
    let report = Report::new(error);
    tracing::warn!(%handle, error = %report, "lease operation failed");
    protocol::internal(report)
}

fn revocation() -> ErrorObjectOwned { ErrorObjectOwned::owned(-32800, "Request cancelled", None::<()>) }
