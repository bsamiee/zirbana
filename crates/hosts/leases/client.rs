use core::borrow::Borrow;
use core::fmt::{self, NumBuffer};
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use hmac_sha256::Hash;
use jsonrpsee_types::Id;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::SessionError;
use crate::wire::{self, Channel, Method};

// --- [IDENTITY] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Process {
    pub pid: u32,
    pub started_at: u64,
    pub group: u32,
    pub pid_namespace: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Label(Arc<str>);

impl Label {
    pub fn try_new(text: impl AsRef<str>) -> Result<Self, SessionError> {
        let value = text.as_ref();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(|| Self(Arc::from(value))).ok_or_else(|| SessionError::InvalidLabel { value: value.to_owned() })
    }
}

impl From<Process> for Label {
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

impl Borrow<str> for Label {
    fn borrow(&self) -> &str { &self.0 }
}

impl AsRef<str> for Label {
    fn as_ref(&self) -> &str { &self.0 }
}

impl fmt::Display for Label {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.write_str(&self.0) }
}

impl FromStr for Label {
    type Err = SessionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::try_new(text) }
}

impl Serialize for Label {
    fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> { output.serialize_str(&self.0) }
}

impl<'wire> Deserialize<'wire> for Label {
    fn deserialize<D: Deserializer<'wire>>(decoder: D) -> Result<Self, D::Error> { Self::try_new(std::borrow::Cow::<str>::deserialize(decoder)?).map_err(serde::de::Error::custom) }
}

// --- [LEASES] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Status {
    pub connections: usize,
    pub leases: BTreeMap<Label, LeaseState>,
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

#[derive(Debug)]
pub struct Client<T>(Channel<T>);

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self::with_frame_limit(transport, wire::FRAME_LIMIT) }

    #[must_use]
    pub fn with_frame_limit(transport: T, limit: NonZero<usize>) -> Self { Self(Channel::new(transport, limit, 0)) }

    pub async fn hold(&mut self, label: &Label) -> Result<(), SessionError> { self.acquire(label, None).await }

    pub async fn hold_for(&mut self, label: &Label, ttl: Duration) -> Result<(), SessionError> { self.acquire(label, Some(ttl_millis(ttl)?)).await }

    pub async fn renew(&mut self, label: &Label, ttl: Duration) -> Result<(), SessionError> { self.0.call(Method::Renew, Some(&Hold { label: label.clone(), ttl_ms: Some(ttl_millis(ttl)?) })).await }

    pub async fn release(&mut self, label: &Label) -> Result<(), SessionError> { self.0.call(Method::Release, Some(&Release { label: label.clone(), mode: ReleaseMode::Grace })).await }

    pub async fn release_now(&mut self, label: &Label) -> Result<(), SessionError> { self.0.call(Method::Release, Some(&Release { label: label.clone(), mode: ReleaseMode::Immediate })).await }

    pub async fn stop_timed(&mut self, label: &Label) -> Result<(), SessionError> { self.0.call(Method::Release, Some(&Release { label: label.clone(), mode: ReleaseMode::Timed })).await }

    pub async fn status(&mut self) -> Result<Status, SessionError> { self.0.call::<(), _>(Method::Status, None).await }

    pub async fn ping(&mut self) -> Result<(), SessionError> { self.0.call::<(), _>(Method::Ping, None).await }

    pub async fn closed(&mut self) -> SessionError {
        match self.0.read().await {
            Err(error) => error,
            Ok(line) => match wire::answer::<serde::de::IgnoredAny>(&line) {
                Ok((Id::Null, Err(error @ SessionError::Refused(_)))) => error,
                _ => SessionError::Unexpected,
            },
        }
    }

    async fn acquire(&mut self, label: &Label, ttl_ms: Option<NonZero<u64>>) -> Result<(), SessionError> {
        let received: Label = self.0.call(Method::Hold, Some(&Hold { label: label.clone(), ttl_ms })).await?;
        (&received == label).ok_or_else(|| SessionError::Mismatch { expected: label.clone(), received })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hold {
    pub(crate) label: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ttl_ms: Option<NonZero<u64>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub(crate) label: Label,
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

fn ttl_millis(ttl: Duration) -> Result<NonZero<u64>, SessionError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(SessionError::InvalidLifetime { ttl })
}
