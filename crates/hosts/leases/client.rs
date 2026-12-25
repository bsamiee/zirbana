use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::task::Poll;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::parent_id;
use std::process;
use std::sync::Arc;

use futures::{FutureExt, SinkExt, StreamExt, stream};
use jsonrpsee_types::{Id, Notification};
use rustix::process::getpgrp;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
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

    pub fn of_this_process() -> Result<Self, LeaseError> { Self::try_new(identity(Pid::from_u32(process::id()))?.0) }

    pub fn of_caller() -> Result<Self, LeaseError> {
        let (shell, above) = identity(Pid::from_u32(parent_id()))?;
        let caller = above.map_or(Ok(shell), |pid| identity(pid).map(|(caller, _)| caller))?;
        Self::try_new(format!("{caller}-{}", getpgrp().as_raw_nonzero()))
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
    Failed { attempts: u32, reason: String },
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
    next: u64,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self { stream: Framed::new(transport, Frame::new(protocol::FRAME_LIMIT)), next: 0 } }

    pub async fn attach(transport: T, limit: NonZero<usize>) -> Result<(Self, LeaseKey), LeaseError> {
        let mut client = Self { next: 1, ..Self::new(transport).with_frame_limit(limit) };
        let (_, key) = Exchange { client: &mut client, awaited: BTreeSet::from([0]) }.answer().await?;
        Ok((client, key?))
    }

    #[must_use]
    pub fn with_frame_limit(self, limit: NonZero<usize>) -> Self { Self { stream: self.stream.map_codec(|_| Frame::new(limit)), ..self } }

    pub async fn hold(&mut self, key: &LeaseKey, ttl: Option<Duration>) -> Result<(), LeaseError> {
        self.call::<IgnoredAny>(Method::Hold, Some(&Hold { key: key.clone(), ttl_ms: ttl.map(millis).transpose()? })).await.map(drop)
    }

    pub async fn renew(&mut self, key: &LeaseKey, ttl: Duration) -> Result<(), LeaseError> { self.call(Method::Renew, Some(&Hold { key: key.clone(), ttl_ms: Some(millis(ttl)?) })).await }

    pub async fn release(&mut self, key: &LeaseKey, mode: ReleaseMode) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Release { key: key.clone(), mode })).await }

    pub async fn status(&mut self) -> Result<Status, LeaseError> { self.call(Method::Status, None::<&()>).await }

    pub async fn ping(&mut self) -> Result<(), LeaseError> { self.call(Method::Ping, None::<&()>).await }

    pub async fn closed(&mut self) -> LeaseError { Exchange { client: self, awaited: BTreeSet::new() }.answer::<IgnoredAny>().await.err().unwrap_or(LeaseError::Closed) }

    pub async fn acquire<R: Serialize, V: DeserializeOwned>(&mut self, requests: impl IntoIterator<Item = LeaseRequest<R>>) -> Result<Vec<Result<Lease<V>, LeaseError>>, LeaseError> {
        let mut asked = self.ask(Method::Fixture, requests.into_iter().map(Some))?;
        let mut leases = BTreeMap::new();
        while !asked.awaited.is_empty() {
            leases.extend([asked.answer().await?]);
        }
        Ok(leases.into_values().collect())
    }

    pub async fn return_lease(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, Some(&Return { handle })).await }

    async fn call<R: DeserializeOwned>(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<R, LeaseError> {
        let (_, answer) = self.ask(method, iter::once(params))?.answer().await?;
        answer
    }

    fn ask(&mut self, method: Method, requests: impl Iterator<Item = Option<impl Serialize>>) -> Result<Exchange<'_, T>, LeaseError> {
        let encoded = (self.next..).zip(requests).map(|(id, params)| protocol::request(id, method, params.as_ref()).map(|frame| (id, frame)));
        let (awaited, frames) = encoded.collect::<Result<(BTreeSet<_>, Vec<_>), LeaseError>>()?;
        self.next = awaited.last().map_or(self.next, |last| last + 1);
        frames.into_iter().try_for_each(|frame| self.stream.start_send_unpin(frame))?;
        Ok(Exchange { client: self, awaited })
    }
}

struct Exchange<'client, T: AsyncWrite + Unpin> {
    client: &'client mut Client<T>,
    awaited: BTreeSet<u64>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Exchange<'_, T> {
    async fn answer<R: DeserializeOwned>(&mut self) -> Result<(u64, Result<R, LeaseError>), LeaseError> {
        let Self { client: Client { stream: transport, next }, awaited } = self;
        let mut lines = stream::poll_fn(|context| match transport.poll_next_unpin(context) {
            Poll::Pending if let Poll::Ready(Err(unsent)) = transport.poll_flush_unpin(context) => Poll::Ready(Some(Err(unsent))),
            line => line,
        });
        loop {
            match protocol::answer(&mut lines).await? {
                (Id::Number(id), answer) if awaited.remove(&id) => break Ok((id, answer)),
                (Id::Number(abandoned), _) if abandoned < *next => (),
                (id, _) => break Err(LeaseError::protocol(format!("an answer to request {id}, which nobody asked"))),
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> Drop for Exchange<'_, T> {
    fn drop(&mut self) {
        let Self { client: Client { stream: transport, .. }, awaited } = self;
        drop(awaited.iter().try_for_each(|id| transport.start_send_unpin(serde_json::to_string(&Notification::new(<&str>::from(Method::Cancel).into(), json!({ "id": id })))?)));
        drop(transport.flush().now_or_never());
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identity(pid: Pid) -> Result<(String, Option<Pid>), LeaseError> {
    let read = || -> Result<_, Option<sysinfo::Error>> {
        let mut system = System::new()?;
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
        let process = system.process(pid).filter(|process| process.start_time() > 0).ok_or(None::<sysinfo::Error>)?;
        let start = cfg_select! {
            target_os = "linux" =>
                format!("{}-{}", process.start_time().saturating_sub(System::boot_time()?), std::os::unix::fs::MetadataExt::ino(&fs_err::metadata("/proc/self/ns/pid").map_err(sysinfo::Error::from)?)),
            _ => process.start_time().to_string(),
        };
        Ok((format!("{pid}-{start}"), process.parent()))
    };
    read().map_err(|source| LeaseError::Process { pid: pid.as_u32(), source })
}

fn millis(ttl: Duration) -> Result<NonZero<u64>, LeaseError> {
    u64::try_from(ttl.as_nanos().div_ceil(Duration::from_millis(1).as_nanos())).ok().and_then(NonZero::new).ok_or(LeaseError::InvalidLifetime { ttl })
}
