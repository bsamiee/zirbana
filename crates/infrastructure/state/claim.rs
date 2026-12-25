use core::any::Any;
use core::fmt::Display;
use core::iter;
use core::ops::Bound::{Included, Unbounded};
use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use futures::future::BoxFuture;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard, watch};
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use crate::encryption::{Readers, Seal};
use crate::environment::Environment;
use crate::errors::StateFailure;
use crate::records::{Address, Change, Draft, Fingerprint, Snapshot, Value};
use crate::store::put;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("since {started} by {user} on {host}, running `{command}` in {program}")]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub program: String,
    pub command: String,
    pub started: Timestamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub write: BTreeSet<String>,
    pub read: BTreeSet<String>,
}

impl Scope {
    #[must_use]
    pub fn everything() -> Self { Self::write([""]) }

    pub fn write(addresses: impl IntoIterator<Item: Display>) -> Self { Self { write: addresses.into_iter().map(|address| address.to_string()).collect(), read: BTreeSet::new() } }

    #[must_use]
    pub fn reading(self, addresses: impl IntoIterator<Item: Display>) -> Self { Self { read: addresses.into_iter().map(|address| address.to_string()).collect(), ..self } }

    #[must_use]
    pub fn writes(&self, address: &impl Display) -> bool { within(&self.write, &address.to_string()) }

    #[must_use]
    pub fn covers(&self, address: &impl Display) -> bool {
        let address = address.to_string();
        [&self.write, &self.read].into_iter().any(|held| within(held, &address))
    }

    pub(crate) fn meets(&self, address: &impl Display) -> bool {
        let address = address.to_string();
        [&self.write, &self.read].into_iter().any(|held| nested(held, &address).is_some())
    }

    pub(crate) fn contested<'scope>(&'scope self, other: &'scope Self) -> Option<&'scope str> {
        let pairs = [(&self.write, &other.write), (&self.write, &other.read), (&self.read, &other.write)];
        pairs.into_iter().find_map(|(ours, theirs)| ours.iter().find_map(|address| nested(theirs, address)))
    }
}

#[derive(Debug)]
#[must_use]
pub struct Claim<A, V> {
    pub(crate) environment: Environment,
    pub(crate) id: Uuid,
    scope: Scope,
    seal: Seal,
    found: Snapshot<A, V>,
    state: watch::Sender<Snapshot<A, V>>,
    log: Mutex<Log<A, V>>,
    presence: Presence,
}

#[derive(Debug)]
pub(crate) struct Presence {
    _held: Box<dyn Any + Send + Sync>,
    renewed: Option<watch::Receiver<Instant>>,
}

impl Presence {
    pub(crate) fn new(held: Box<dyn Any + Send + Sync>, renewed: Option<watch::Receiver<Instant>>) -> Self { Self { _held: held, renewed } }
}

#[derive(Debug)]
struct Log<A, V> {
    next: u64,
    is_released: bool,
    written: Vec<Change<A, V>>,
    unanswered: Option<Unanswered<A, V>>,
}

#[derive(Debug)]
struct Unanswered<A, V> {
    entry: Bytes,
    changes: Vec<Change<A, V>>,
    state: Snapshot<A, V>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    pub(crate) fn new(environment: Environment, id: Uuid, scope: Scope, (found, seal): (Snapshot<A, V>, Seal), presence: Presence) -> Self {
        let state = watch::Sender::new(found.within(&scope));
        Self { environment, id, scope, seal, found, state, log: Mutex::new(Log { next: 1, is_released: false, written: Vec::new(), unanswered: None }), presence }
    }

    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

    #[must_use]
    pub const fn found(&self) -> &Snapshot<A, V> { &self.found }

    #[must_use]
    pub fn state(&self) -> Snapshot<A, V> { self.state.borrow().clone() }

    pub async fn set(&self, address: A, value: Option<V>) -> Result<(), StateFailure> {
        let setting = self.update(|draft| {
            draft.require_current();
            draft.set(address, value)
        });
        setting.await
    }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Draft<'_, A, V>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let (log, mut draft) = self.begin().await?;
        let output = change(&mut draft)?;
        self.commit(log, draft).await?;
        Ok(output)
    }

    async fn begin(&self) -> Result<(MutexGuard<'_, Log<A, V>>, Draft<'_, A, V>), StateFailure> {
        let mut log = self.log.lock().await;
        (!log.is_released).ok_or_else(|| self.environment.ended())?;
        let requires_current = self.append(&mut log).await?;
        Ok((log, Draft { state: self.state(), changes: Vec::new(), scope: &self.scope, requires_current }))
    }

    async fn commit(&self, mut log: MutexGuard<'_, Log<A, V>>, Draft { state, changes, requires_current, .. }: Draft<'_, A, V>) -> Result<(), StateFailure> {
        if !changes.is_empty() {
            log.unanswered = Some(Unanswered { entry: self.seal.seal(&self.environment.entry(self.id, log.next), serde_json::to_vec(&changes)?)?, changes, state });
        }
        let is_written = self.append(&mut log).await?;
        drop(log);
        if is_written || requires_current { self.require_current().await } else { Ok(()) }
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.environment.require_held(self.id).await }

    pub fn fence(&self) -> impl Fn() -> BoxFuture<'static, Result<(), StateFailure>> + Send + Sync + use<A, V> {
        let (environment, id, renewed) = (self.environment.clone(), self.id, self.presence.renewed.clone());
        move || {
            let (environment, renewed) = (environment.clone(), renewed.clone());
            Box::pin(async move {
                match timeout(environment.lease / 6, environment.require_held(id)).await {
                    Ok(answer @ (Ok(()) | Err(StateFailure::Ended { .. }))) => answer,
                    Ok(Err(_)) | Err(_) => renewed.is_none_or(|renewed| renewed.borrow().elapsed() < environment.lease).ok_or_else(|| environment.ended()),
                }
            })
        }
    }

    pub async fn require_basis(&self, planned: &BTreeMap<A, Fingerprint>, carried: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        self.require_current().await?;
        let state = self.state();
        let is_kept = |address: &A, value: &V| Ok::<_, serde_json::Error>(planned.get(address) == Some(&Fingerprint::of(value)?) || carried(address, value));
        let differing = state.iter().find_map(|(address, value)| is_kept(address, value).map(|kept| (!kept).then_some(address)).transpose()).transpose()?;
        let changed = differing.or_else(|| planned.keys().find(|address| state.get(address).is_none()));
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { environment: self.environment.name(), address: address.to_string() }))
    }

    pub async fn release(&self) -> Result<(), StateFailure> { self.fold(None).await?.ok_or_else(|| self.environment.ended()) }

    pub(crate) async fn fold(&self, readers: Option<&Readers>) -> Result<bool, StateFailure> {
        let mut log = self.log.lock().await;
        log.is_released = true;
        self.append(&mut log).await?;
        Box::pin(self.environment.fold(self.id, &log.written, readers)).await
    }

    async fn append(&self, log: &mut Log<A, V>) -> Result<bool, StateFailure> {
        let Some(Unanswered { entry, .. }) = &log.unanswered else { return Ok(false) };
        put(&*self.environment.store, &self.environment.entry(self.id, log.next), None, entry).await?.ok_or_else(|| self.environment.ended())?;
        if let Some(Unanswered { changes, state, .. }) = log.unanswered.take() {
            self.state.send_replace(state);
            log.written.extend(changes);
            log.next += 1;
        }
        Ok(true)
    }
}

fn within(held: &BTreeSet<String>, address: &str) -> bool {
    let mut parents = iter::successors(Some(address), |child| child.rsplit_once('/').map(|(parent, _)| parent));
    held.contains("") || parents.any(|parent| held.contains(parent))
}

fn nested<'scope>(held: &'scope BTreeSet<String>, address: &'scope str) -> Option<&'scope str> {
    within(held, address).then_some(address).or_else(|| {
        let inside = if address.is_empty() { String::new() } else { format!("{address}/") };
        held.range::<str, _>((Included(inside.as_str()), Unbounded)).next().map(String::as_str).filter(|first| first.starts_with(&inside))
    })
}
