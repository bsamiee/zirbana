use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Arc;

use futures::{SinkExt, StreamExt};
#[cfg(unix)]
use hmac_sha256::Hash;
use jsonrpsee_types::Id;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio_util::codec::Framed;

use crate::LeaseError;
#[cfg(unix)]
use crate::process::Process;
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

#[cfg(unix)]
impl From<Process> for LeaseKey {
    fn from(Process { pid, started_at, group, pid_namespace }: Process) -> Self {
        let namespace = pid_namespace.map_or_default(|namespace| format!(":{namespace}"));
        Self(Arc::from(hex::encode(Hash::hash(format!("{pid}:{started_at}:{group}{namespace}").as_bytes()))))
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[serde(transparent)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
        let mut stream = Framed::new(transport, Frame::new(limit));
        let key = protocol::answer_to(&Id::Number(0), &mut stream).await?;
        Ok((Self { stream, limit, next: 1 }, key))
    }

    pub async fn hold(&mut self, key: &LeaseKey, ttl: Option<Duration>) -> Result<(), LeaseError> {
        self.call::<IgnoredAny>(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms: ttl.map(millis).transpose()? })).await.map(drop)
    }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey, mode: ReleaseMode) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Release { key: key.clone(), mode })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.call(Method::Status, None::<&()>).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.call(Method::Ping, None::<&()>).await }

    pub async fn closed(&mut self) -> LeaseError {
        let ended = protocol::answer_to::<IgnoredAny>(&Id::Null, &mut self.stream).await;
        ended.err().unwrap_or_else(unsolicited)
    }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Vec<Result<Lease<V>, LeaseError>> {
        self.exchange(Method::Fixture, requests.into_iter().map(Some)).await
    }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Return { handle })).await }

    async fn call<R: DeserializeOwned>(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<R, LeaseError> {
        self.exchange(method, iter::once(params)).await.pop().unwrap_or(Err(LeaseError::Closed))
    }

    async fn exchange<R: DeserializeOwned>(&mut self, method: Method, requests: impl Iterator<Item = Option<impl Serialize>>) -> Vec<Result<R, LeaseError>> {
        let (mut answers, mut frames) = (BTreeMap::new(), VecDeque::new());
        for params in requests {
            let encoded = protocol::request(self.next, method, params.as_ref(), self.limit).map(|frame| frames.push_back(frame));
            answers.insert(self.next, encoded.err().map(Err));
            self.next = self.next.wrapping_add(1);
        }
        let (count, window) = (frames.len(), Semaphore::new(protocol::PENDING.get()));
        let (mut sink, mut lines) = (&mut self.stream).split();
        let sending = async {
            for frame in frames {
                window.acquire().await.map_err(io::Error::other)?.forget();
                sink.send(frame).await?;
            }
            Ok::<_, LeaseError>(())
        };
        let receiving = async {
            for _ in 0..count {
                match protocol::answer(&mut lines).await? {
                    (Id::Number(id), reply) if let Some(awaited @ None) = answers.get_mut(&id) => *awaited = Some(reply),
                    (Id::Null, Err(error)) => return Err(error),
                    _ => return Err(unsolicited()),
                }
                window.add_permits(1);
            }
            Ok(())
        };
        let mut failure = tokio::select! {
            biased;
            received = receiving => received.err(),
            Err(unsent) = sending => Some(unsent),
        };
        answers.into_values().map(|answer| answer.unwrap_or_else(|| Err(failure.take().unwrap_or(LeaseError::Closed)))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsolicited() -> LeaseError { LeaseError::protocol("an unsolicited response") }

fn millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
