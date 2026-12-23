use core::borrow::Borrow;
use core::fmt::{self, NumBuffer};
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use hmac_sha256::Hash;
use jsonrpsee_types::Id;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::LeaseError;
use crate::process::Process;
use crate::protocol::{self, Channel, Method, Step};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LeaseKey(Arc<str>);

impl LeaseKey {
    pub fn try_new(text: impl AsRef<str>) -> Result<Self, LeaseError> {
        let value = text.as_ref();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(|| Self(Arc::from(value))).ok_or_else(|| LeaseError::InvalidKey { value: value.to_owned() })
    }
}

impl From<Process> for LeaseKey {
    fn from(Process { pid, started_at, group, pid_namespace }: Process) -> Self {
        let mut buffer = NumBuffer::new();
        let mut hash = Hash::new();
        for (index, value) in [Some(u64::from(pid)), Some(started_at), Some(u64::from(group)), pid_namespace].into_iter().flatten().enumerate() {
            if index > 0 {
                hash.update(":");
            }
            hash.update(value.format_into(&mut buffer));
        }
        Self(Arc::from(&*const_hex::Buffer::<32>::new().format(&hash.finalize())))
    }
}

impl Borrow<str> for LeaseKey {
    fn borrow(&self) -> &str { &self.0 }
}

impl AsRef<str> for LeaseKey {
    fn as_ref(&self) -> &str { &self.0 }
}

impl fmt::Display for LeaseKey {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.write_str(&self.0) }
}

impl FromStr for LeaseKey {
    type Err = LeaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_new(text) }
}

impl Serialize for LeaseKey {
    fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> { output.serialize_str(&self.0) }
}

impl<'protocol> Deserialize<'protocol> for LeaseKey {
    fn deserialize<D: Deserializer<'protocol>>(decoder: D) -> Result<Self, D::Error> { Self::try_new(std::borrow::Cow::<str>::deserialize(decoder)?).map_err(serde::de::Error::custom) }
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

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReleaseMode {
    #[default]
    Grace,
    Immediate,
    Timed,
}

// --- [EXCLUSIVE_LEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Handle(pub(crate) NonZero<u64>);

impl fmt::Display for Handle {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.fmt(output) }
}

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
    pub const fn shared(request: R) -> Self { Self { request, instance: Isolation::Shared, ttl_ms: None } }

    #[must_use]
    pub const fn exclusive(request: R) -> Self { Self { request, instance: Isolation::Exclusive, ttl_ms: None } }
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cancel<'line> {
    #[serde(borrow)]
    pub(crate) id: Id<'line>,
}

// --- [CLIENT]

#[derive(Debug)]
pub struct Client<T>(Channel<T>);

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self::with_frame_limit(transport, protocol::FRAME_LIMIT) }

    #[must_use]
    pub fn with_frame_limit(transport: T, limit: NonZero<usize>) -> Self { Self(Channel::new(transport, limit, 0)) }

    pub async fn attach(transport: T, limit: NonZero<usize>) -> Result<(Self, LeaseKey), LeaseError> {
        let mut client = Self(Channel::new(transport, limit, 1));
        let key = client.0.answer(&Id::Number(0)).await?;
        Ok((client, key))
    }

    pub async fn hold(&mut self, key: &LeaseKey) -> Result<(), LeaseError> { self.request_hold(key, None).await }

    pub async fn hold_for(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.request_hold(key, Some(ttl_millis(ttl)?)).await }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.0.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(ttl_millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Release { key: key.clone(), mode: ReleaseMode::Grace })).await }

    pub async fn release_now(&mut self, key: &LeaseKey) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Release { key: key.clone(), mode: ReleaseMode::Immediate })).await }

    pub async fn stop_timed(&mut self, key: &LeaseKey) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Release { key: key.clone(), mode: ReleaseMode::Timed })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.0.call::<(), _>(Method::Status, None).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.0.call::<(), _>(Method::Ping, None).await }

    pub async fn closed(&mut self) -> LeaseError {
        match self.0.read().await {
            Err(error) => error,
            Ok(line) => match protocol::answer::<serde::de::IgnoredAny>(&line) {
                Ok((Id::Null, Err(error @ LeaseError::Refused(_)))) => error,
                _ => LeaseError::Unexpected,
            },
        }
    }

    async fn request_hold(&mut self, key: &LeaseKey, ttl_ms: Option<NonZero<u64>>) -> Result<(), LeaseError> {
        let received: LeaseKey = self.0.call(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms })).await?;
        (&received == key).ok_or_else(|| LeaseError::Mismatch { expected: key.clone(), received })
    }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, request: &LeaseRequest<R>) -> Result<Lease<V>, LeaseError> { self.0.call(Method::Fixture, Some(request)).await }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Return { handle })).await }

    pub async fn acquire_all<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Vec<Result<Lease<V>, LeaseError>> {
        let mut requests = requests.into_iter();
        let mut awaiting = BTreeMap::new();
        let mut ordered = Vec::new();
        let failure = loop {
            while awaiting.len() < protocol::PENDING.get() {
                match requests.next() {
                    Some(request) => {
                        let position = ordered.len();
                        ordered.push(match self.0.request(Method::Fixture, Some(&request)) {
                            Ok((id, frame)) => {
                                self.0.queue(frame);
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
            let response = match self.0.step(true).await {
                Ok(Step::Received(Ok(line))) => protocol::answer(&line),
                Ok(Step::Received(Err(error))) | Err(error) => Err(error),
                Ok(Step::Closed) => Err(LeaseError::Closed),
                Ok(Step::Flushed) => continue,
            };
            match response {
                Ok((id, reply)) => match awaiting.remove(&id).and_then(|index| ordered.get_mut(index)) {
                    Some(slot) => *slot = Some(reply),
                    None =>
                        break Some(match (id, reply) {
                            (Id::Null, Err(error)) => error,
                            _ => LeaseError::Unexpected,
                        }),
                },
                Err(error) => break Some(error),
            }
        };
        let mut failure = failure.into_iter();
        ordered.into_iter().map(|result| result.unwrap_or_else(|| Err(failure.next().unwrap_or(LeaseError::Closed)))).chain(requests.map(|_| Err(LeaseError::Closed))).collect()
    }

    #[must_use]
    pub fn into_inner(self) -> T { self.0.into_inner() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ttl_millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
