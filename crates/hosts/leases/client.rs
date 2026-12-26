use core::{iter, mem::DropGuard, num::NonZero, task::Poll, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{FutureExt, SinkExt, StreamExt, stream};
use jsonrpsee_types::{Id, Notification};
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::Framed;

use crate::protocol::{self, Frame, Hold, Method, ReleaseExclusive, ReleaseShared};
use crate::{Handle, Lease, LeaseError, LeaseKey, LeaseRequest, ReleaseMode, Status};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Client<T> {
    stream: Framed<T, Frame>,
    next: u64,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self { stream: Framed::new(transport, Frame::new(protocol::DEFAULT_FRAME_LIMIT)), next: 0 } }

    pub async fn attach(transport: T, limit: NonZero<usize>) -> Result<(Self, LeaseKey), LeaseError> {
        let mut client = Self { stream: Framed::new(transport, Frame::new(limit)), next: 1 };
        let (_, key) = Exchange { client: &mut client, pending: BTreeSet::from([0]) }.answer().await?;
        Ok((client, key?))
    }

    #[must_use]
    pub fn with_frame_limit(self, limit: NonZero<usize>) -> Self { Self { stream: self.stream.map_codec(|_| Frame::new(limit)), ..self } }

    pub async fn hold(&mut self, key: &LeaseKey, ttl: Option<Duration>) -> Result<(), LeaseError> {
        let held = self.call::<LeaseKey>(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms: ttl.map(ttl_millis).transpose()? })).await?;
        (held == *key).ok_or_else(|| LeaseError::protocol(format!("a hold for `{held}` instead of `{key}`")))
    }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(ttl_millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey, mode: ReleaseMode) -> Result<(), LeaseError> { self.call(Method::Release, Some(&ReleaseShared { key: key.clone(), mode })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.call(Method::Status, None::<&()>).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.call(Method::Ping, None::<&()>).await }

    pub async fn closed(&mut self) -> LeaseError { Exchange { client: self, pending: BTreeSet::new() }.answer::<IgnoredAny>().await.err().unwrap_or(LeaseError::Closed) }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Result<Vec<Result<Lease<V>, LeaseError>>, LeaseError> {
        let first = self.next;
        let exchange = self.send(Method::Acquire, requests.into_iter().map(Some))?;
        let mut exchange = DropGuard::new(exchange, |mut abandoned| abandoned.pending.extend(first..abandoned.client.next));
        let mut leases = BTreeMap::new();
        while !exchange.pending.is_empty() {
            leases.extend([exchange.answer().await?]);
        }
        let mut exchange = DropGuard::dismiss(exchange);
        exchange.pending.extend(leases.iter().filter_map(|(&id, answer)| matches!(answer, Err(LeaseError::Protocol { .. })).then_some(id)));
        Ok(leases.into_values().collect())
    }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, Some(&ReleaseExclusive { handle })).await }

    async fn call<R: DeserializeOwned>(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<R, LeaseError> {
        let (_, answer) = self.send(method, iter::once(params))?.answer().await?;
        answer
    }

    fn send(&mut self, method: Method, requests: impl Iterator<Item = Option<impl Serialize>>) -> Result<Exchange<'_, T>, LeaseError> {
        let encoded = (self.next..).zip(requests).map(|(id, params)| protocol::request(id, method, params.as_ref()).map(|frame| (id, frame)));
        let (pending, frames) = encoded.collect::<Result<(BTreeSet<_>, Vec<_>), LeaseError>>()?;
        self.next = pending.last().map_or(self.next, |last| last + 1);
        frames.into_iter().try_for_each(|frame| self.stream.start_send_unpin(frame))?;
        Ok(Exchange { client: self, pending })
    }
}

struct Exchange<'client, T: AsyncWrite + Unpin> {
    client: &'client mut Client<T>,
    pending: BTreeSet<u64>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Exchange<'_, T> {
    async fn answer<R: DeserializeOwned>(&mut self) -> Result<(u64, Result<R, LeaseError>), LeaseError> {
        let Self { client: Client { stream, next }, pending } = self;
        let mut lines = stream::poll_fn(|context| match stream.poll_next_unpin(context) {
            Poll::Pending if let Poll::Ready(Err(unsent)) = stream.poll_flush_unpin(context) => Poll::Ready(Some(Err(unsent))),
            line => line,
        });
        loop {
            match protocol::answer(&mut lines).await? {
                (Id::Number(id), answer) if pending.remove(&id) => break Ok((id, answer)),
                (Id::Number(abandoned), _) if abandoned < *next => (),
                (id, _) => break Err(LeaseError::protocol(format!("an answer to request {id}, which nobody asked"))),
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> Drop for Exchange<'_, T> {
    fn drop(&mut self) {
        let Self { client: Client { stream, .. }, pending } = self;
        drop(pending.iter().try_for_each(|id| stream.start_send_unpin(serde_json::to_string(&Notification::new(<&str>::from(Method::Cancel).into(), json!({ "id": id })))?)));
        drop(stream.flush().now_or_never());
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ttl_millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
