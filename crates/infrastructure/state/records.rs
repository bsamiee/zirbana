use core::fmt::{Debug, Display};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use hmac_sha256::{HMAC, Hash};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::hex::Hex;
use serde_with::serde_as;
use uuid::Uuid;

use crate::claim::Scope;
use crate::errors::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MODEL]

pub trait Value: Clone + Debug + DeserializeOwned + Send + Serialize + Sync + 'static {}

impl<T: Clone + Debug + DeserializeOwned + Send + Serialize + Sync + 'static> Value for T {}

pub trait Address: Display + Ord + Value {
    fn contains(&self, other: &Self) -> bool;
}

impl Address for String {
    fn contains(&self, other: &Self) -> bool { self.is_empty() || other.strip_prefix(self.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) }
}

pub trait Receipt: PartialEq + Value {
    fn follows(&self, _held: &[Self]) -> bool { true }

    fn completes(&self) -> bool { true }
}

impl Receipt for String {}

impl Receipt for serde_json::Value {}

pub trait Model: Clone + Debug + PartialEq + Send + Sync + 'static {
    type Address: Address;
    type Action: Display + PartialEq + Value;
    type Inputs: PartialEq + Value;
    type Account: PartialEq + Value;
    type Basis: PartialEq + Value;
    type Receipt: Receipt;
    type Outputs: Default + Value;
}

// --- [IDENTITY]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    #[must_use]
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sequence {
    pub generation: u64,
    pub step: u64,
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct Fingerprint(#[serde_as(as = "Hex")] [u8; 32]);

impl Fingerprint {
    pub fn of(value: &impl Serialize) -> Result<Self, serde_json::Error> { canonical(value).map(|bytes| Self(Hash::hash(&bytes))) }

    pub fn keyed(key: &[u8], value: &impl Serialize) -> Result<Self, serde_json::Error> { canonical(value).map(|bytes| Self(HMAC::mac(&bytes, key))) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub record: Option<Fingerprint>,
    pub request: Option<Sequence>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "", transparent)]
pub struct Basis<A: Address>(#[serde_as(as = "Vec<(_, _)>")] pub BTreeMap<A, Position>);

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Intent<M: Model> {
    pub inputs: M::Inputs,
    pub account: Option<M::Account>,
    pub dependencies: BTreeSet<M::Address>,
    pub protected: bool,
}

impl<M: Model> Intent<M> {
    #[must_use]
    pub const fn new(inputs: M::Inputs) -> Self { Self { inputs, account: None, dependencies: BTreeSet::new(), protected: false } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Outcome {
    #[display("applied")]
    Applied,
    #[display("rejected: {reason}")]
    Rejected { reason: String },
    #[display("settled as absent")]
    Absent,
    #[display("settled as an existing object")]
    Found,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub at: Timestamp,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Request<M: Model> {
    pub id: Uuid,
    pub address: M::Address,
    pub action: M::Action,
    pub intent: Intent<M>,
    pub basis: M::Basis,
    pub at: Timestamp,
    pub dispatched: Option<Timestamp>,
    pub receipts: Vec<M::Receipt>,
    pub outputs: M::Outputs,
    pub settlement: Option<Settlement>,
}

impl<M: Model> Request<M> {
    #[must_use]
    pub const fn is_open(&self) -> bool { self.settlement.is_none() }

    #[must_use]
    pub fn stands(&self) -> bool { self.settlement.as_ref().is_none_or(|settled| matches!(settled.outcome, Outcome::Applied | Outcome::Found)) }

    fn receive(&mut self, receipt: M::Receipt) -> Result<(), StateFailure> {
        let repeated = self.receipts.last() == Some(&receipt);
        (repeated || self.is_open() && receipt.follows(&self.receipts)).ok_or_else(|| self.conflict("cannot accept this receipt after the recorded ones"))?;
        self.receipts.extend((!repeated).then_some(receipt));
        Ok(())
    }

    fn settle(&mut self, outcome: Outcome, at: Timestamp) -> Result<bool, StateFailure> {
        let proven = match (&outcome, self.receipts.last()) {
            (Outcome::Rejected { .. } | Outcome::Absent, _) | (Outcome::Applied, None) => true,
            (Outcome::Applied | Outcome::Found, Some(last)) => last.completes(),
            (Outcome::Found, None) => false,
        };
        match &self.settlement {
            Some(held) => (held.outcome == outcome).then_some(false).ok_or_else(|| self.conflict(format_args!("is already {}", held.outcome))),
            None => {
                proven.ok_or_else(|| self.conflict("has no receipt of a completed change"))?;
                self.settlement = Some(Settlement { at, outcome });
                Ok(true)
            }
        }
    }

    fn conflict(&self, reason: impl Display) -> StateFailure { StateFailure::conflict(&format_args!("request {} to {} {}", self.id, self.action, self.address), reason) }
}

// --- [RECORDS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Record<M: Model> {
    pub intent: Intent<M>,
    pub request: Option<Uuid>,
    pub receipt: Option<M::Receipt>,
    pub outputs: M::Outputs,
}

impl<M: Model> From<Request<M>> for Record<M> {
    fn from(Request { id, intent, mut receipts, outputs, .. }: Request<M>) -> Self { Self { intent, request: Some(id), receipt: receipts.pop(), outputs } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Release<A: Address> {
    pub revision: Revision,
    pub fingerprint: Fingerprint,
    pub addresses: BTreeSet<A>,
    pub source: Option<Revision>,
    pub requests: BTreeSet<Uuid>,
    begun: Option<Sequence>,
    applied: Option<Sequence>,
}

impl<A: Address> Release<A> {
    #[must_use]
    pub const fn is_pending(&self) -> bool { self.begun.is_some() }

    fn covers(&self, address: &A) -> bool { self.addresses.iter().any(|held| held.contains(address)) }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone)]
pub struct Snapshot<M: Model> {
    records: BTreeMap<M::Address, Arc<Record<M>>>,
    requests: BTreeMap<Sequence, Arc<Request<M>>>,
    releases: BTreeMap<Revision, Arc<Release<M::Address>>>,
    clock: Sequence,
}

impl<M: Model> Default for Snapshot<M> {
    fn default() -> Self { Self { records: BTreeMap::new(), requests: BTreeMap::new(), releases: BTreeMap::new(), clock: Sequence::default() } }
}

impl<M: Model> Snapshot<M> {
    // --- [READS]

    #[must_use]
    pub fn record(&self, address: &M::Address) -> Option<&Record<M>> { self.records.get(address).map(AsRef::as_ref) }

    pub fn records(&self) -> impl DoubleEndedIterator<Item = (&M::Address, &Record<M>)> { self.records.iter().map(|(address, record)| (address, record.as_ref())) }

    pub fn dependents(&self, address: &M::Address) -> impl Iterator<Item = &M::Address> { self.records().filter(move |(_, record)| record.intent.dependencies.contains(address)).map(|(held, _)| held) }

    pub fn requests(&self) -> impl DoubleEndedIterator<Item = &Request<M>> { self.requests.values().map(AsRef::as_ref) }

    #[must_use]
    pub fn request(&self, id: Uuid) -> Option<&Request<M>> { self.requests().rfind(|request| request.id == id) }

    #[must_use]
    pub fn latest(&self, address: &M::Address) -> Option<&Request<M>> { self.requests().rfind(|request| request.address == *address) }

    pub fn releases(&self) -> impl Iterator<Item = &Release<M::Address>> {
        let mut applied = self.releases.values().filter(|release| release.applied.is_some()).map(AsRef::as_ref).collect::<Vec<_>>();
        applied.sort_unstable_by_key(|release| core::cmp::Reverse(release.applied));
        applied.into_iter()
    }

    #[must_use]
    pub fn release(&self, revision: Revision) -> Option<&Release<M::Address>> { self.releases.get(&revision).map(AsRef::as_ref) }

    #[must_use]
    pub fn applied(&self, address: &M::Address) -> Option<&Release<M::Address>> { self.releases().find(|release| release.covers(address)) }

    #[must_use]
    pub fn pending(&self, address: &M::Address) -> Option<&Release<M::Address>> {
        self.releases.values().filter(|release| release.is_pending() && release.covers(address)).max_by_key(|release| release.begun).map(AsRef::as_ref)
    }

    pub fn basis(&self) -> Result<Basis<M::Address>, StateFailure> {
        let mut positions = BTreeMap::<_, Position>::new();
        for (address, record) in &self.records {
            positions.entry(address.clone()).or_default().record = Some(Fingerprint::of(record)?);
        }
        self.requests.iter().for_each(|(sequence, request)| positions.entry(request.address.clone()).or_default().request = Some(*sequence));
        Ok(Basis(positions))
    }

    pub(crate) fn moved(&self, Basis(expected): &Basis<M::Address>, carried: impl Fn(&Request<M>) -> bool) -> Result<Option<M::Address>, StateFailure> {
        let Basis(current) = self.basis()?;
        let kept = |address: &M::Address| {
            let [planned, held] = [expected, &current].map(|positions| positions.get(address).copied().unwrap_or_default());
            let since = self
                .requests
                .iter()
                .filter(|(sequence, request)| request.address == *address && request.stands() && Some(**sequence) > planned.request)
                .map(|(_, request)| carried(request))
                .collect::<Vec<_>>();
            since.iter().all(|own| *own) && (planned.record == held.record || !since.is_empty())
        };
        Ok(expected.keys().chain(current.keys()).find(|address| !kept(address)).cloned())
    }

    #[must_use]
    pub fn within(&self, scope: Option<&Scope<M::Address>>) -> Self {
        let covered = |address: &M::Address| scope.is_none_or(|scope| scope.covers(address));
        Self {
            records: self.records.iter().filter(|(address, _)| covered(address)).map(|(address, record)| (address.clone(), Arc::clone(record))).collect(),
            requests: self.requests.iter().filter(|(_, request)| covered(&request.address)).map(|(sequence, request)| (*sequence, Arc::clone(request))).collect(),
            releases: self.releases.iter().filter(|(_, release)| scope.is_none_or(|scope| scope.meets(&release.addresses))).map(|(revision, release)| (*revision, Arc::clone(release))).collect(),
            clock: self.clock,
        }
    }

    // --- [REQUESTS]

    pub fn intend(&mut self, address: M::Address, action: M::Action, intent: Intent<M>, basis: M::Basis, at: Timestamp) -> Result<Uuid, StateFailure> {
        match self.latest(&address).filter(|request| request.is_open()) {
            Some(open) if open.action == action && open.intent == intent => Ok(open.id),
            Some(open) => Err(open.conflict("is unsettled. Recover it before another change to this address")),
            None => {
                let request = Request { id: Uuid::new_v4(), address, action, intent, basis, at, dispatched: None, receipts: Vec::new(), outputs: M::Outputs::default(), settlement: None };
                let id = request.id;
                let sequence = self.advance();
                self.requests.insert(sequence, Arc::new(request));
                Ok(id)
            }
        }
    }

    pub fn dispatch(&mut self, request: Uuid, at: Timestamp) -> Result<(), StateFailure> {
        let held = self.request_mut(request)?;
        held.is_open().ok_or_else(|| held.conflict("is settled and cannot be sent again"))?;
        held.dispatched.get_or_insert(at);
        Ok(())
    }

    pub fn receive(&mut self, request: Uuid, receipt: M::Receipt) -> Result<(), StateFailure> { self.request_mut(request)?.receive(receipt) }

    pub fn finish(&mut self, request: Uuid, outcome: Outcome, at: Timestamp) -> Result<(), StateFailure> {
        let held = self.request_mut(request)?;
        (held.settle(outcome, at)? && held.stands()).then(|| held.clone()).map_or(Ok(()), |held| self.set(held.address.clone(), Some(held.into())))
    }

    pub fn complete(&mut self, request: Uuid, receipt: Option<M::Receipt>, outputs: Option<M::Outputs>, at: Timestamp) -> Result<(), StateFailure> {
        let (held, stands) = (self.request_mut(request)?, outputs.is_some());
        receipt.map_or(Ok(()), |receipt| held.receive(receipt))?;
        let settled = held.settle(Outcome::Applied, at)?.then(|| {
            held.outputs = outputs.unwrap_or_default();
            held.clone()
        });
        settled.map_or(Ok(()), |settled| self.set(settled.address.clone(), stands.then(|| settled.into())))
    }

    fn request_mut(&mut self, id: Uuid) -> Result<&mut Request<M>, StateFailure> {
        self.requests.values_mut().rfind(|request| request.id == id).map(Arc::make_mut).ok_or_else(|| StateFailure::conflict(&format_args!("request {id}"), "was never recorded"))
    }

    // --- [RECORDS]

    pub fn set(&mut self, address: M::Address, record: Option<Record<M>>) -> Result<(), StateFailure> {
        match (self.record(&address), record) {
            (Some(held), None) if held.intent.protected => Err(StateFailure::conflict(&address, "is protected. Apply a change that clears its protection before removing it")),
            (Some(held), Some(next)) if serde_json::to_vec(held)? == serde_json::to_vec(&next)? => Ok(()),
            (_, None) => {
                self.records.remove(&address);
                Ok(())
            }
            (_, Some(next)) => {
                self.records.insert(address, Arc::new(next));
                Ok(())
            }
        }
    }

    pub fn rename(&mut self, from: &M::Address, to: &M::Address) -> Result<(), StateFailure> {
        self.records.contains_key(to).then_some(()).map_or(Ok(()), |()| Err(StateFailure::conflict(to, format_args!("already has a record, so {from} cannot take its address"))))?;
        let moved = |addresses: &mut BTreeSet<M::Address>| addresses.remove(from) && addresses.insert(to.clone());
        for request in self.requests.values_mut().filter(|request| request.address == *from || request.intent.dependencies.contains(from)) {
            let request = Arc::make_mut(request);
            moved(&mut request.intent.dependencies);
            if request.address == *from {
                request.address.clone_from(to);
            }
        }
        for record in self.records.values_mut().filter(|record| record.intent.dependencies.contains(from)) {
            moved(&mut Arc::make_mut(record).intent.dependencies);
        }
        for release in self.releases.values_mut().filter(|release| release.addresses.contains(from)) {
            moved(&mut Arc::make_mut(release).addresses);
        }
        let record = self.records.remove(from);
        self.records.extend(record.map(|record| (to.clone(), record)));
        Ok(())
    }

    // --- [RELEASES]

    pub fn begin_release(&mut self, revision: Revision, fingerprint: Fingerprint, addresses: BTreeSet<M::Address>, source: Option<Revision>) -> Result<(), StateFailure> {
        let conflict = |reason| Err(StateFailure::conflict(&format_args!("release {revision}"), reason));
        let applied = match self.release(revision) {
            Some(held) if held.fingerprint != fingerprint || held.addresses != addresses => return conflict("already names a different release"),
            Some(held) if held.applied.is_some() && addresses.iter().any(|address| self.applied(address).is_none_or(|current| current.revision != revision)) =>
                return conflict("was replaced by a later release"),
            held => held.and_then(|held| held.applied),
        };
        source.is_none_or(|source| source != revision && self.releases.contains_key(&source)).ok_or(()).or_else(|()| conflict("names a source release that is not recorded"))?;
        let covered = |release: &Release<M::Address>| release.is_pending() && release.addresses.iter().all(|held| addresses.iter().any(|address| address.contains(held)));
        self.releases.values_mut().filter(|release| covered(release)).for_each(|release| Arc::make_mut(release).begun = None);
        let begun = Some(self.advance());
        self.releases.insert(revision, Arc::new(Release { revision, fingerprint, addresses, source, requests: BTreeSet::new(), begun, applied }));
        Ok(())
    }

    pub fn commit_release(&mut self, revision: Revision) -> Result<(), StateFailure> {
        let applied = Some(self.advance());
        let held = self.releases.get(&revision).filter(|release| release.is_pending()).ok_or_else(|| StateFailure::conflict(&format_args!("release {revision}"), "is not pending"))?;
        let requests = self.records.iter().filter(|(address, _)| held.covers(address)).filter_map(|(_, record)| record.request).collect();
        let release = Release { requests, begun: None, applied, ..Release::clone(held) };
        self.releases.insert(revision, Arc::new(release));
        Ok(())
    }

    pub fn withdraw_release(&mut self, revision: Revision) { self.releases.get_mut(&revision).into_iter().for_each(|release| Arc::make_mut(release).begun = None); }

    pub fn forget_release(&mut self, revision: Revision) -> Result<(), StateFailure> {
        let Some(held) = self.release(revision) else { return Ok(()) };
        let standing = held.is_pending() || held.addresses.iter().any(|address| self.applied(address).is_some_and(|current| current.revision == revision));
        let needed = standing || self.releases.values().any(|release| release.source == Some(revision));
        (!needed).ok_or_else(|| StateFailure::conflict(&format_args!("release {revision}"), "is in use, or is the source of a retained release"))?;
        self.releases.remove(&revision);
        Ok(())
    }

    // --- [CHANGES]

    const fn advance(&mut self) -> Sequence {
        self.clock.step += 1;
        self.clock
    }

    pub(crate) fn at(self, generation: u64) -> Self { Self { clock: Sequence { generation, step: 0 }, ..self } }

    pub(crate) fn prune(&mut self) {
        let applied = self.requests.values().map(|request| (request.address.clone(), self.applied(&request.address).and_then(|release| release.applied))).collect::<BTreeMap<_, _>>();
        let superseded = |sequence: &Sequence, request: &Request<M>| applied.get(&request.address).copied().flatten().is_some_and(|release| *sequence < release);
        let standing = self.requests.iter().filter(|(sequence, request)| superseded(sequence, request)).map(|(_, request)| (request.address.clone(), request.id)).collect::<BTreeMap<_, _>>();
        let retained = self.releases.values().flat_map(|release| release.requests.iter().copied()).chain(standing.into_values()).collect::<BTreeSet<_>>();
        self.requests.retain(|sequence, request| request.is_open() || !superseded(sequence, request) || retained.contains(&request.id));
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(crate) struct Delta<M: Model> {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    records: Vec<(M::Address, Option<Arc<Record<M>>>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    requests: Vec<(Sequence, Option<Arc<Request<M>>>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    releases: Vec<(Revision, Option<Arc<Release<M::Address>>>)>,
}

impl<M: Model> Delta<M> {
    pub(crate) fn between(before: &Snapshot<M>, after: &Snapshot<M>) -> Self {
        Self { records: changes(&before.records, &after.records), requests: changes(&before.requests, &after.requests), releases: changes(&before.releases, &after.releases) }
    }

    pub(crate) const fn is_empty(&self) -> bool { self.records.is_empty() && self.requests.is_empty() && self.releases.is_empty() }

    pub(crate) fn addresses<'held>(&'held self, before: &'held Snapshot<M>) -> impl Iterator<Item = &'held M::Address> {
        let requests = self.requests.iter().filter_map(|(_, request)| request.as_ref()).map(|request| &request.address);
        let releases = self.releases.iter().filter_map(|(revision, release)| release.as_ref().or_else(|| before.releases.get(revision))).flat_map(|release| &release.addresses);
        self.records.iter().map(|(address, _)| address).chain(requests).chain(releases)
    }

    pub(crate) fn replay(changes: impl IntoIterator<Item = Self>) -> Snapshot<M> {
        changes.into_iter().fold(Snapshot::default(), |mut held, Self { records, requests, releases }| {
            apply(&mut held.records, records);
            apply(&mut held.requests, requests);
            apply(&mut held.releases, releases);
            held
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn canonical(value: &impl Serialize) -> Result<Vec<u8>, serde_json::Error> {
    let mut contents = serde_json::to_value(value)?;
    contents.sort_all_objects();
    serde_json::to_vec(&contents)
}

fn changes<K: Clone + Ord, V>(before: &BTreeMap<K, Arc<V>>, after: &BTreeMap<K, Arc<V>>) -> Vec<(K, Option<Arc<V>>)> {
    let removed = before.keys().filter(|key| !after.contains_key(key)).map(|key| (key.clone(), None));
    let written = after.iter().filter(|(key, value)| before.get(key).is_none_or(|held| !Arc::ptr_eq(held, value))).map(|(key, value)| (key.clone(), Some(Arc::clone(value))));
    removed.chain(written).collect()
}

fn apply<K: Ord, V>(held: &mut BTreeMap<K, V>, changes: Vec<(K, Option<V>)>) {
    changes.into_iter().for_each(|(key, value)| match value {
        Some(value) => drop(held.insert(key, value)),
        None => drop(held.remove(&key)),
    });
}
