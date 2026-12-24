use core::any::Any;
use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use jiff::Timestamp;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use crate::encryption::{Readers, Seal, Vault};
use crate::environment::{Environment, Head, Log};
use crate::errors::StateFailure;
use crate::records::{Basis, Delta, Intent, Model, Outcome, Request, Snapshot};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Scope<M: Model> {
    pub write: BTreeSet<M::Address>,
    pub read: BTreeSet<M::Address>,
}

impl<M: Model> Scope<M> {
    pub fn write(addresses: impl IntoIterator<Item = M::Address>) -> Self { Self { write: addresses.into_iter().collect(), read: BTreeSet::new() } }

    #[must_use]
    pub fn covers(&self, address: &M::Address) -> bool { [&self.write, &self.read].into_iter().any(|held| within::<M>(held, address)) }

    pub(crate) fn meets(&self, addresses: &BTreeSet<M::Address>) -> bool { [&self.write, &self.read].into_iter().any(|held| overlap::<M>(held, addresses).is_some()) }

    pub(crate) fn contested(&self, other: &Self) -> Option<&M::Address> {
        [(&self.write, &other.write), (&self.write, &other.read), (&self.read, &other.write)].into_iter().find_map(|(ours, theirs)| overlap::<M>(ours, theirs))
    }
}

#[derive(Debug)]
#[must_use]
pub struct Claim<M: Model> {
    pub(crate) environment: Environment,
    pub(crate) id: Uuid,
    pub(crate) generation: u64,
    scope: Option<Scope<M>>,
    seal: Seal,
    state: watch::Sender<Arc<Snapshot<M>>>,
    writer: Mutex<Option<Writer<M>>>,
    _presence: Box<dyn Any + Send + Sync>,
}

#[derive(Debug)]
struct Writer<M: Model> {
    step: u64,
    base: Arc<Snapshot<M>>,
    sending: Option<(Bytes, Arc<Snapshot<M>>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M: Model> Claim<M> {
    pub(crate) fn new(environment: Environment, (id, generation): (Uuid, u64), scope: Option<Scope<M>>, (state, seal): (Snapshot<M>, Seal), presence: Box<dyn Any + Send + Sync>) -> Self {
        let state = Arc::new(state);
        let writer = Writer { step: 1, base: Arc::clone(&state), sending: None };
        Self { environment, id, generation, scope, seal, state: watch::Sender::new(state), writer: Mutex::new(Some(writer)), _presence: presence }
    }

    // --- [CHANGES]

    #[must_use]
    pub fn state(&self) -> Arc<Snapshot<M>> { Arc::clone(&self.state.borrow()) }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot<M>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let mut held = self.writer.lock().await;
        let writer = held.as_mut().ok_or_else(|| self.environment.ended())?;
        self.settle(writer).await?;
        let state = self.state();
        let mut draft = Snapshot::clone(&state);
        let output = change(&mut draft)?;
        let delta = Delta::between(&state, &draft);
        if delta.is_empty() {
            self.stands(writer).await?;
        } else {
            let outside = delta.addresses(&state).find(|address| self.scope.as_ref().is_some_and(|scope| !within::<M>(&scope.write, address)));
            outside.map_or(Ok(()), |address| Err(StateFailure::Unclaimed { address: address.to_string() }))?;
            let contents = serde_json::to_vec(&delta).map_err(StateFailure::from)?;
            writer.sending = Some((self.seal.seal(&self.environment.entry(self.generation, writer.step), contents)?, Arc::new(draft)));
            self.settle(writer).await?;
        }
        Ok(output)
    }

    pub async fn intend(&self, address: M::Address, action: M::Action, intent: Intent<M>, basis: M::Basis, at: Timestamp) -> Result<Uuid, StateFailure> {
        self.update(|state| state.intend(address, action, intent, basis, at)).await
    }

    pub async fn dispatch(&self, request: Uuid, at: Timestamp) -> Result<(), StateFailure> { self.update(|state| state.dispatch(request, at)).await }

    pub async fn receive(&self, request: Uuid, receipt: M::Receipt) -> Result<(), StateFailure> { self.update(|state| state.receive(request, receipt)).await }

    pub async fn finish(&self, request: Uuid, outcome: Outcome, at: Timestamp) -> Result<(), StateFailure> { self.update(|state| state.finish(request, outcome, at)).await }

    pub async fn complete(&self, request: Uuid, receipt: Option<M::Receipt>, outputs: Option<M::Outputs>, at: Timestamp) -> Result<(), StateFailure> {
        self.update(|state| state.complete(request, receipt, outputs, at)).await
    }

    // --- [CONDITIONS]

    pub async fn require_current(&self) -> Result<(), StateFailure> {
        let mut held = self.writer.lock().await;
        let writer = held.as_mut().ok_or_else(|| self.environment.ended())?;
        self.settle(writer).await?;
        self.stands(writer).await
    }

    pub async fn require_basis(&self, expected: &Basis<M>, carried: impl Fn(&Request<M>) -> bool) -> Result<(), StateFailure> {
        self.require_current().await?;
        let moved = self.state().moved(expected, carried)?;
        moved.map_or(Ok(()), |address| Err(StateFailure::Changed { environment: self.environment.name.clone(), address: address.to_string() }))
    }

    // --- [COMPLETION]

    pub async fn checkpoint(&self) -> Result<(), StateFailure> { self.fold(true, None).await }

    pub async fn release(&self) -> Result<(), StateFailure> {
        self.fold(false, None).await?;
        self.environment.discard(vec![self.environment.mark(self.id)]).await;
        Ok(())
    }

    pub async fn release_after<T, E>(self, outcome: Result<T, E>, combine: impl FnOnce(E, StateFailure) -> E) -> Result<T, E>
    where E: From<StateFailure> {
        match (outcome, self.release().await) {
            (Err(source), Err(release)) => Err(combine(source, release)),
            (Ok(_), Err(release)) => Err(release.into()),
            (outcome, Ok(())) => outcome,
        }
    }

    pub(crate) async fn fold(&self, keep: bool, readers: Option<Readers>) -> Result<(), StateFailure> {
        let mut lock = self.writer.lock().await;
        let Some(writer) = lock.as_mut() else { return Ok(()) };
        self.settle(writer).await?;
        self.stands(writer).await?;
        let (environment, fresh, id) = (&self.environment, readers.map(Vault::create).transpose()?, Uuid::new_v4());
        let mut current = environment.open::<M>().await?;
        while let Some(head) = current.value.clone().filter(|head| head.log(self.id).is_some()) {
            match self.folded(&head, writer, keep, (id, fresh.as_ref())).await {
                Ok((next, obsolete)) =>
                    if current.replace(next).await? {
                        environment.discard(obsolete).await;
                        break;
                    },
                Err(missing) => {
                    let latest = environment.open().await?;
                    (latest.version != current.version).ok_or(missing)?;
                    current = latest;
                }
            }
        }
        if keep {
            writer.base = self.state()
        } else {
            *lock = None
        }
        Ok(())
    }

    async fn folded(&self, head: &Head<M>, writer: &Writer<M>, keep: bool, (id, fresh): (Uuid, Option<&(Vault, Seal)>)) -> Result<(Head<M>, Vec<Path>), StateFailure> {
        let (environment, last) = (&self.environment, writer.step - 1);
        let own = |log: &Log<M>| log.generation == self.generation;
        let ended = head.logs.iter().filter(|log| log.claim.is_none()).map(|log| (log.generation, log.folded)).collect();
        let (mut obsolete, mut changes): (Vec<_>, Vec<_>) = environment.entries::<M>(ended, &self.seal).await?.into_iter().unzip();
        obsolete.extend(head.logs.iter().filter(|log| own(log)).flat_map(|log| log.folded + 1..=last).map(|step| environment.entry(self.generation, step)));
        changes.extend(Some(Delta::between(&writer.base, &self.state())).filter(|change| !change.is_empty()));
        let standing = head.logs.iter().filter(|log| log.claim.is_some() && (keep || !own(log))).cloned();
        let logs = standing.map(|log| Log { folded: if own(&log) { last } else { log.folded }, ..log }).collect();
        if changes.is_empty() && fresh.is_none() {
            return Ok((Head { logs, ..head.clone() }, obsolete));
        }
        let (vault, seal) = fresh.map_or((head.vault.as_ref(), &self.seal), |(vault, seal)| (Some(vault), seal));
        let mut merged = Delta::replay(environment.folded(head, &self.seal).await?.into_iter().chain(changes));
        merged.prune();
        environment.save(id, &merged, seal).await?;
        obsolete.extend(head.checkpoint.filter(|replaced| *replaced != id).map(|replaced| environment.checkpoint(replaced)));
        Ok((Head { logs, checkpoint: Some(id), vault: vault.cloned(), ..head.clone() }, obsolete))
    }

    // --- [JOURNAL]

    async fn stands(&self, writer: &Writer<M>) -> Result<(), StateFailure> {
        self.environment.store.read(&self.environment.entry(self.generation, writer.step)).await?.map_or(Ok(()), |_| Err(self.environment.ended()))
    }

    async fn settle(&self, writer: &mut Writer<M>) -> Result<(), StateFailure> {
        let Some((entry, state)) = &writer.sending else { return Ok(()) };
        put(&*self.environment.store, &self.environment.entry(self.generation, writer.step), None, entry).await?.map_err(|_| self.environment.ended())?;
        self.state.send_replace(Arc::clone(state));
        writer.step += 1;
        writer.sending = None;
        Ok(())
    }
}

fn within<M: Model>(held: &BTreeSet<M::Address>, address: &M::Address) -> bool { held.iter().any(|parent| M::contains(parent, address)) }

fn overlap<'held, M: Model>(held: &'held BTreeSet<M::Address>, other: &BTreeSet<M::Address>) -> Option<&'held M::Address> {
    held.iter().find(|address| other.iter().any(|rival| M::contains(address, rival) || M::contains(rival, address)))
}
