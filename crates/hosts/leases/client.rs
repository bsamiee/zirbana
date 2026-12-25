use core::iter;
use core::mem::DropGuard;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{FutureExt, SinkExt, StreamExt, stream};
use jsonrpsee_types::{Id, Notification};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::Framed;

use crate::LeaseError;
use crate::protocol::{self, Frame, Method};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::AsRef, derive_more::Display, serde_with::DeserializeFromStr, serde_with::SerializeDisplay)]
#[as_ref(str)]
pub struct LeaseKey(Arc<str>);

impl LeaseKey {
    pub fn try_new(text: impl AsRef<str>) -> Result<Self, LeaseError> {
        let value = text.as_ref();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(|| Self(Arc::from(value))).ok_or_else(|| LeaseError::InvalidKey { value: value.to_owned() })
    }
}

impl FromStr for LeaseKey {
    type Err = LeaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_new(text) }
}

// --- [SHARED_LEASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Status {
    pub connections: usize,
    pub leases: BTreeMap<LeaseKey, LeaseState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
    Held { holders: usize, expires_in_ms: Option<u64> },
    Grace { expires_in_ms: Option<u64> },
    Queued { waiters: usize },
    Cleaning { waiters: usize },
    Failed { attempts: u32, retry_in_ms: Option<u64>, reason: String },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hold {
    pub(crate) key: LeaseKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ttl_ms: Option<NonZero<u64>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub(crate) key: LeaseKey,
    #[serde(default)]
    pub(crate) mode: ReleaseMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseMode {
    #[default]
    Grace,
    Immediate,
    Timed,
}

// --- [EXCLUSIVE_LEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
pub struct Handle(pub(crate) NonZero<u64>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    #[serde(rename = "own")]
    Exclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRequest<R> {
    pub request: R,
    #[serde(default)]
    pub instance: Isolation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<NonZero<u64>>,
}

impl<R> LeaseRequest<R> {
    #[must_use]
    pub const fn new(request: R, instance: Isolation) -> Self { Self { request, instance, ttl_ms: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Lease<V> {
    pub handle: Handle,
    pub values: V,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Return {
    pub(crate) handle: Handle,
}

// --- [CLIENT]

#[derive(Debug)]
pub struct Client<T> {
    stream: Framed<T, Frame>,
    limit: NonZero<usize>,
    next: u64,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self { stream: Framed::new(transport, Frame::new(protocol::FRAME_LIMIT)), limit: protocol::FRAME_LIMIT, next: 0 } }

    pub async fn attach(transport: T, limit: NonZero<usize>) -> Result<(Self, LeaseKey), LeaseError> {
        let mut client = Self { next: 1, ..Self::new(transport).with_frame_limit(limit) };
        let key = protocol::answer_to(&Id::Number(0), &mut client.stream).await?;
        Ok((client, key))
    }

    #[must_use]
    pub fn with_frame_limit(self, limit: NonZero<usize>) -> Self { Self { stream: self.stream.map_codec(|_| Frame::new(limit)), limit, ..self } }

    pub async fn hold(&mut self, key: &LeaseKey, ttl: Option<Duration>) -> Result<(), LeaseError> {
        self.call::<IgnoredAny>(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms: ttl.map(millis).transpose()? })).await.map(drop)
    }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey, mode: ReleaseMode) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Release { key: key.clone(), mode })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.call(Method::Status, None::<&()>).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.call(Method::Ping, None::<&()>).await }

    pub async fn closed(&mut self) -> LeaseError {
        match protocol::answer::<IgnoredAny>(&mut self.stream, self.next).await {
            Ok((Id::Null, Err(error))) | Err(error) => error,
            Ok(_) => unsolicited(),
        }
    }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Vec<Result<Lease<V>, LeaseError>> {
        self.exchange(Method::Fixture, requests.into_iter().map(Some)).await
    }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Return { handle })).await }

    async fn call<R: DeserializeOwned>(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<R, LeaseError> {
        self.exchange(method, iter::once(params)).await.pop().unwrap_or(Err(LeaseError::Closed))
    }

    async fn exchange<R: DeserializeOwned>(&mut self, method: Method, requests: impl Iterator<Item = Option<impl Serialize>>) -> Vec<Result<R, LeaseError>> {
        let (mut answers, mut refused, first) = (BTreeMap::new(), Vec::new(), self.next);
        let (awaited, frames): (BTreeSet<_>, Vec<_>) = (first..)
            .zip(requests)
            .filter_map(|(id, params)| match protocol::request(id, method, params.as_ref(), self.limit) {
                Ok(frame) => Some((id, Ok(frame))),
                Err(unencoded) => {
                    answers.insert(id, Err(unencoded));
                    None
                }
            })
            .unzip();
        self.next = awaited.last().map_or(first, |last| last + 1);
        let mut frames = stream::iter(frames);
        let mut asked = DropGuard::new((&mut self.stream, awaited), |(transport, abandoned)| {
            drop(transport.send_all(&mut stream::iter(abandoned.into_iter().map(cancellation))).now_or_never());
        });
        let (transport, waiting) = &mut *asked;
        let (mut sink, mut lines) = transport.split();
        let receiving = async {
            for _ in 0..waiting.len() {
                match protocol::answer(&mut lines, first).await? {
                    (Id::Number(id), answer) if waiting.remove(&id) => drop(answers.insert(id, answer)),
                    (Id::Null, Err(error)) => refused.push(error),
                    _ => return Err(unsolicited()),
                }
            }
            Ok(())
        };
        let failure = tokio::select! {
            biased;
            received = receiving => received.err(),
            Err(unsent) = sink.send_all(&mut frames) => Some(unsent),
        };
        let causes = refused.into_iter().chain(failure).chain(iter::repeat_with(|| LeaseError::Closed));
        answers.extend(waiting.iter().copied().zip(causes.map(Err)));
        answers.into_values().collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cancellation(id: u64) -> Result<String, LeaseError> { Ok(serde_json::to_string(&Notification::new(<&str>::from(Method::Cancel).into(), json!({ "id": id })))?) }

fn unsolicited() -> LeaseError { LeaseError::protocol("an unsolicited response") }

fn millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
