#[cfg(unix)]
use core::fmt::NumBuffer;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

#[cfg(unix)]
use hmac_sha256::Hash;
use jsonrpsee_types::Id;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::LeaseError;
#[cfg(unix)]
use crate::process::Process;
use crate::protocol::{self, Channel, Method, Step};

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
        let mut buffer = NumBuffer::new();
        let mut hash = Hash::new();
        for (index, value) in [Some(u64::from(pid)), Some(started_at), Some(u64::from(group)), pid_namespace].into_iter().flatten().enumerate() {
            if index > 0 {
                hash.update(":");
            }
            hash.update(value.format_into(&mut buffer));
        }
        Self(Arc::from(hex::encode(hash.finalize())))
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
    pub fn new(transport: T) -> Self { Self(Channel::new(transport, protocol::FRAME_LIMIT, 0)) }

    pub async fn attach(transport: T, limit: NonZero<usize>) -> Result<(Self, LeaseKey), LeaseError> {
        let mut client = Self(Channel::new(transport, limit, 1));
        let key = client.0.answer(&Id::Number(0)).await?;
        Ok((client, key))
    }

    pub async fn hold(&mut self, key: &LeaseKey) -> Result<(), LeaseError> { self.request_hold(key, None).await }

    pub async fn hold_for(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.request_hold(key, Some(ttl_millis(ttl)?)).await }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.0.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(ttl_millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey, mode: ReleaseMode) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Release { key: key.clone(), mode })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.0.call(Method::Status, None::<&()>).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.0.call(Method::Ping, None::<&()>).await }

    pub async fn closed(&mut self) -> LeaseError {
        match self.0.read().await {
            Err(error) => error,
            Ok(message) => match protocol::answer::<serde::de::IgnoredAny>(&message) {
                Ok((Id::Null, Err(error @ LeaseError::Refused(_)))) => error,
                _ => unsolicited(),
            },
        }
    }

    async fn request_hold(&mut self, key: &LeaseKey, ttl_ms: Option<NonZero<u64>>) -> Result<(), LeaseError> {
        self.0.call::<serde::de::IgnoredAny>(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms })).await.map(drop)
    }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, request: &LeaseRequest<R>) -> Result<Lease<V>, LeaseError> { self.0.call(Method::Fixture, Some(request)).await }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.0.call(Method::Release, Some(&Return { handle })).await }

    pub async fn acquire_all<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Vec<Result<Lease<V>, LeaseError>> {
        let mut requests = requests.into_iter();
        let mut answers = Vec::new();
        let exchange = async {
            let mut awaiting = BTreeMap::new();
            loop {
                while awaiting.len() < protocol::PENDING.get()
                    && let Some(request) = requests.next()
                {
                    let asked = self.0.request(Method::Fixture, Some(&request)).map(|id| awaiting.insert(id, answers.len()));
                    answers.push(asked.err().map(Err));
                }
                if awaiting.is_empty() {
                    break Ok(());
                }
                match self.0.step(true).await? {
                    Step::Flushed => (),
                    Step::Closed => break Err(LeaseError::Closed),
                    Step::Received(message) => match protocol::answer(&message?)? {
                        (id, reply) if let Some(answer) = awaiting.remove(&id).and_then(|position| answers.get_mut(position)) => *answer = Some(reply),
                        (Id::Null, Err(error)) => break Err(error),
                        _ => break Err(unsolicited()),
                    },
                }
            }
        };
        let mut failure = exchange.await.err();
        let answered = answers.into_iter().map(|answer| answer.unwrap_or_else(|| Err(failure.take().unwrap_or(LeaseError::Closed)))).collect::<Vec<_>>();
        answered.into_iter().chain(requests.map(|_| Err(LeaseError::Closed))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsolicited() -> LeaseError { LeaseError::protocol("an unsolicited response") }

fn ttl_millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
