use core::ops::Bound::{Included, Unbounded};
use core::{any::Any, fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::BoxFuture;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use crate::encryption::{Readers, Seal};
use crate::journal::{Entry, Writer};
use crate::records::{Address, Change, Draft, Fingerprint, Snapshot, Value};
use crate::{environment::Environment, errors::StateFailure};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OWNERSHIP]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("since {started} by {user} on {host}, running `{command}` in {program}")]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub program: String,
    pub command: String,
    #[schemars(with = "String")]
    pub started: Timestamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    pub fn reading(mut self, addresses: impl IntoIterator<Item: Display>) -> Self {
        self.read.extend(addresses.into_iter().map(|address| address.to_string()));
        self
    }

    #[must_use]
    pub fn writes(&self, address: &impl Display) -> bool { contains_address(&self.write, &address.to_string()) }

    #[must_use]
    pub fn covers(&self, address: &impl Display) -> bool {
        let address = address.to_string();
        [&self.write, &self.read].into_iter().any(|held| contains_address(held, &address))
    }

    pub(crate) fn overlaps(&self, address: &impl Display) -> bool {
        let address = address.to_string();
        [&self.write, &self.read].into_iter().any(|held| overlapping_address(held, &address).is_some())
    }

    pub(crate) fn write_conflict<'scope>(&'scope self, other: &'scope Self) -> Option<&'scope str> {
        let pairs = [(&self.write, &other.write), (&self.write, &other.read), (&self.read, &other.write)];
        pairs.into_iter().find_map(|(ours, theirs)| ours.iter().find_map(|address| overlapping_address(theirs, address)))
    }
}

#[derive(Debug)]
pub(crate) struct ClaimGuard {
    released: watch::Sender<bool>,
    _held: Box<dyn Any + Send + Sync>,
    renewed: Option<watch::Sender<Option<Instant>>>,
}

impl ClaimGuard {
    pub(crate) fn new(held: Box<dyn Any + Send + Sync>, renewed: Option<watch::Sender<Option<Instant>>>) -> Self { Self { released: watch::Sender::new(false), _held: held, renewed } }

    fn end(&self) {
        self.released.send_replace(true);
        self.renewed.iter().for_each(|renewed| renewed.send_modify(|last| *last = None));
    }
}

// --- [WRITES]

#[derive(Debug)]
struct Changes<A, V> {
    written: Vec<Change<A, V>>,
    writer: Writer<(Vec<Change<A, V>>, Snapshot<A, V>)>,
}

// --- [CLAIMS]

#[derive(Debug)]
#[must_use]
pub struct Claim<A, V> {
    pub(crate) environment: Environment,
    id: Uuid,
    scope: Scope,
    pub(crate) seal: Seal,
    found: Snapshot<A, V>,
    state: watch::Sender<Snapshot<A, V>>,
    changes: Mutex<Changes<A, V>>,
    guard: ClaimGuard,
}

impl<A: Address, V: Value> Claim<A, V> {
    pub(crate) fn new(environment: Environment, id: Uuid, scope: Scope, (found, seal): (Snapshot<A, V>, Seal), guard: ClaimGuard) -> Self {
        let state = watch::Sender::new(found.within(&scope));
        let changes = Mutex::new(Changes { written: Vec::new(), writer: Writer::new(environment.journal(id), 1) });
        Self { environment, id, scope, seal, found, state, changes, guard }
    }

    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

    #[must_use]
    pub const fn found(&self) -> &Snapshot<A, V> { &self.found }

    #[must_use]
    pub fn state(&self) -> Snapshot<A, V> { self.state.borrow().clone() }

    pub async fn set(&self, address: A, value: Option<V>) -> Result<(), StateFailure> { self.update(|draft| draft.set(address, value)).await }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Draft<'_, A, V>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let mut written = self.changes.lock().await;
        self.require_open()?;
        self.settle(&mut written).await?;
        let mut draft = Draft { state: self.state(), changes: Vec::new(), scope: &self.scope };
        let output = change(&mut draft)?;
        let Draft { state, changes, .. } = draft;
        if !changes.is_empty() {
            let position = written.writer.position();
            let contents = self.seal.seal(&self.environment.journal(self.id).entry(position), serde_json::to_vec(&changes).map_err(StateFailure::from)?)?;
            written.writer.stage(Entry { contents, after: position + 1, outcome: (changes, state) });
            self.settle(&mut written).await?;
        }
        drop(written);
        self.require_current().await?;
        Ok(output)
    }

    pub(crate) fn require_whole(&self) -> Result<(), StateFailure> { self.scope.writes(&"").ok_or_else(|| StateFailure::conflict(&self.environment, "requires a claim on the entire environment")) }

    fn require_open(&self) -> Result<(), StateFailure> { (!*self.guard.released.borrow()).ok_or_else(|| self.environment.ended()) }

    pub async fn require_current(&self) -> Result<(), StateFailure> {
        self.require_open()?;
        self.environment.require_held(self.id, self.guard.renewed.as_ref()).await?;
        self.require_open()
    }

    pub fn fence(&self) -> impl Fn() -> BoxFuture<'static, Result<(), StateFailure>> + Send + Sync + use<A, V> {
        let (environment, id, renewed) = (self.environment.clone(), self.id, self.guard.renewed.clone());
        let released = self.guard.released.subscribe();
        move || {
            let (environment, renewed, mut released) = (environment.clone(), renewed.clone(), released.clone());
            Box::pin(async move {
                let checking = async {
                    let current = environment.require_held(id, renewed.as_ref());
                    let Some(last) = &renewed else { return current.await };
                    match timeout(environment.lease / 6, current).await {
                        Ok(Err(StateFailure::Store(_))) | Err(_) => environment.require_live(Some(last)),
                        Ok(answer) => answer,
                    }
                };
                tokio::select! {
                    biased;
                    _ = released.wait_for(|ended| *ended) => Err(environment.ended()),
                    result = checking => result,
                }?;
                (!*released.borrow() && !released.is_closed()).ok_or_else(|| environment.ended())
            })
        }
    }

    pub async fn require_basis(&self, planned: &BTreeMap<A, Fingerprint>, accepted: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        let mut written = self.changes.lock().await;
        self.require_open()?;
        self.settle(&mut written).await?;
        self.require_current().await?;
        let state = self.state();
        let is_kept = |address: &A, value: &V| Ok::<_, serde_json::Error>(planned.get(address) == Some(&Fingerprint::of(value)?) || accepted(address, value));
        let differing = state.iter().find_map(|(address, value)| is_kept(address, value).map(|kept| (!kept).then_some(address)).transpose()).transpose()?;
        let changed = differing.or_else(|| planned.keys().find(|address| state.get(address).is_none()));
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { environment: self.environment.name(), address: address.to_string() }))
    }

    pub async fn release(&self) -> Result<(), StateFailure> { self.release_with_readers(None).await?.ok_or_else(|| self.environment.ended()) }

    pub(crate) async fn rewrite(&self, change: impl Future<Output = Result<(), StateFailure>>) -> Result<(), StateFailure> {
        let rewriting = async {
            self.require_whole()?;
            self.require_current().await?;
            let mut written = self.changes.lock().await;
            self.require_open()?;
            self.settle(&mut written).await?;
            drop(written);
            change.await
        };
        match rewriting.await {
            Ok(()) => {
                self.guard.end();
                Ok(())
            }
            Err(failure) => {
                drop(self.release().await);
                Err(failure)
            }
        }
    }

    pub(crate) async fn release_with_readers(&self, readers: Option<&Readers>) -> Result<bool, StateFailure> {
        self.guard.released.send_replace(true);
        let mut changes = self.changes.lock().await;
        self.settle(&mut changes).await?;
        let released = Box::pin(self.environment.release_claim(self.id, &changes.written, readers, self.guard.renewed.as_ref())).await?;
        self.guard.end();
        Ok(released)
    }

    async fn settle(&self, changes: &mut Changes<A, V>) -> Result<(), StateFailure> {
        self.environment.require_live(self.guard.renewed.as_ref())?;
        let applied = changes.writer.settle().await.inspect_err(|failure| {
            if matches!(failure, StateFailure::Ended { .. }) {
                self.guard.end();
            }
        })?;
        if let Some((applied, state)) = applied {
            self.state.send_replace(state);
            changes.written.extend(applied);
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn contains_address(held: &BTreeSet<String>, address: &str) -> bool {
    held.contains("") || iter::successors(Some(address), |child| child.rsplit_once('/').map(|(parent, _)| parent)).any(|parent| held.contains(parent))
}

fn overlapping_address<'scope>(held: &'scope BTreeSet<String>, address: &'scope str) -> Option<&'scope str> {
    contains_address(held, address).then_some(address).or_else(|| {
        let inside = if address.is_empty() { String::new() } else { format!("{address}/") };
        held.range::<str, _>((Included(inside.as_str()), Unbounded)).next().map(String::as_str).filter(|first| first.starts_with(&inside))
    })
}
