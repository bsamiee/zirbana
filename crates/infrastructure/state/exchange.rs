use core::fmt::Debug;
use core::iter::Sum;
use core::{num::Saturating, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::stream::{self, Stream, StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;

use self::publication::Publication;
use crate::Scope;
use crate::document::Document;
use crate::encryption::Readers;
use crate::errors::StateFailure;
use crate::partition::{MAX_CONCURRENT_REQUESTS, Partition};
use crate::records::{Address, Fingerprint, Value};

// --- [MODULES] -------------------------------------------------------------------------

mod ledger;
mod publication;
mod reading;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Exchange: Clone + Debug + Default + PartialEq + Send + Sync + 'static {
    type Environment: Address = String;
    type Address: Address = String;
    type Target: Address = String;
    type Host: Clone + PartialEq + Value = String;
    type Terms: Clone + PartialEq + Value;
    type Server: Clone + PartialEq + Value = String;
    type Supply: Clone + Value;
    type Demand: Clone + PartialEq + Sum + Value = Saturating<u32>;
    type Credential: Clone + PartialEq + Value;

    fn draw(server: &Self::Server, terms: &Self::Terms, generation: Uuid) -> Self::Credential;
    fn fingerprint(supply: &Self::Supply) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(supply) }
}

#[derive(Debug, Clone)]
pub struct Offer<E: Exchange> {
    pub object: E::Address,
    pub terms: E::Terms,
    pub consumers: BTreeSet<E::Environment>,
}

#[derive(Debug, Clone)]
pub struct Home<E: Exchange> {
    pub server: E::Server,
    pub supply: Option<E::Supply>,
}

#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
#[derive(Debug, Clone)]
pub struct Declaration<E: Exchange> {
    pub scope: Scope,
    pub hosts: BTreeMap<E::Target, Option<E::Host>> = BTreeMap::new(),
    pub offers: Vec<Offer<E>> = Vec::new(),
    pub homes: BTreeMap<E::Address, Home<E>> = BTreeMap::new(),
    pub uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>> = BTreeMap::new(),
}

impl<E: Exchange> Declaration<E> {
    fn owned(&self) -> impl Iterator<Item = (&(E::Address, ContractId<E::Environment>), &Use<E>)> { self.uses.iter().filter(|((program, _), _)| self.scope.writes(program)) }
    fn producers(&self) -> BTreeSet<E::Environment> { self.owned().map(|((_, contract), _)| contract.producer.clone()).collect() }
}

#[derive(Clone, derive_more::Debug)]
pub struct Participant<E: Exchange> {
    pub environment: E::Environment,
    pub readers: Option<Readers>,
    pub exchange: Partition,
    #[debug(skip)]
    pub renames: Arc<dyn Fn(&E::Address) -> E::Address + Send + Sync>,
}

impl<E: Exchange> Participant<E> {
    pub async fn read(&self, others: impl IntoIterator<Item = E::Environment>) -> Reading<E> {
        let own = self.answer(&self.environment).await;
        self.reading(own, others.into_iter().collect()).await
    }

    pub fn changes<Others: IntoIterator<Item = E::Environment>>(&self, others: Others, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<E, Others> {
        stream::select_all(others.into_iter().map(|other| self.document(&other).changes(interval).map_ok(drop).boxed()).collect::<Vec<_>>())
    }

    async fn reading(&self, own: Result<Arc<Publication<E>>, Absence>, others: BTreeSet<E::Environment>) -> Reading<E> {
        let asking = stream::iter(others.into_iter().filter(|of| *of != self.environment)).map(async |of| {
            let answer = self.answer(&of).await;
            (of, answer)
        });
        let others = asking.buffer_unordered(MAX_CONCURRENT_REQUESTS).collect::<BTreeMap<_, _>>().await;
        Reading { participant: self.clone(), publications: others.into_iter().chain([(self.environment.clone(), own)]).collect(), at: Timestamp::now() }
    }

    async fn answer(&self, of: &E::Environment) -> Result<Arc<Publication<E>>, Absence> {
        let publication = self.document(of).read().await?.ok_or(Absence::Ungranted)?;
        Ok(Arc::new(if *of == self.environment { publication.renamed(&*self.renames) } else { publication }))
    }

    // --- [PUBLISHING]

    pub async fn publish(&self, declaration: &Declaration<E>) -> Result<(), StateFailure> { self.revise(declaration, |former| Ok(former.using(declaration))).await.map(drop) }

    pub async fn resupply(&self, supply: impl Fn(&E::Address, &E::Supply) -> Option<E::Supply>) -> Result<(), StateFailure> {
        self.revise(&Declaration { scope: Scope::default(), .. }, |former| Ok(former.resupplied(&supply))).await.map(drop)
    }

    async fn lend(&self, ledger: &Ledger<E>, declaration: &Declaration<E>) -> Result<Publication<E>, StateFailure> {
        self.revise(declaration, |former| ledger.publication(former.using(declaration), declaration)).await
    }

    async fn revise(&self, declaration: &Declaration<E>, change: impl Fn(Publication<E>) -> Result<Publication<E>, StateFailure>) -> Result<Publication<E>, StateFailure> {
        let document = self.document(&self.environment);
        let next = |former: Option<Publication<E>>| self.presented(former, declaration, &change);
        match document.read().await? {
            None if next(None)?.is_empty() => Ok(Publication::default()),
            Some(_) | None => document.try_revise(|former| next(former).map(|next| (next.clone(), next))).await,
        }
    }

    fn presented(
        &self,
        former: Option<Publication<E>>,
        Declaration { scope, hosts: declared, .. }: &Declaration<E>,
        change: impl Fn(Publication<E>) -> Result<Publication<E>, StateFailure>,
    ) -> Result<Publication<E>, StateFailure> {
        let next = change(former.map_or_default(|former| former.renamed(&*self.renames)))?;
        let is_used = |target: &E::Target| next.uses.values().any(|used| used.on.contains(target));
        let published = next.hosts.iter().filter(|(target, _)| !scope.writes(*target) || declared.contains_key(*target) || is_used(target));
        let observed = declared.iter().filter_map(|(target, host)| Some((target, host.as_ref()?)));
        let hosts = published.chain(observed).map(|(target, host)| (target.clone(), host.clone())).collect();
        Ok(Publication { readers: self.readers.clone(), hosts, ..next })
    }

    fn document(&self, of: &E::Environment) -> Document<Publication<E>> { Partition { key: None, ..self.exchange.clone() }.document(&of.to_string()) }

    // --- [LENDING]

    pub async fn is_reconciled(&self, ledger: &Ledger<E>, declaration: &Declaration<E>) -> Result<bool, StateFailure> {
        let reading = self.read(ledger.consumers(declaration)).await;
        let observed = ledger.clone().observe(&reading, declaration)?;
        let next = |former: Option<Publication<E>>| self.presented(former, declaration, |former| observed.publication(former, declaration));
        let is_published = match reading.publication(&self.environment) {
            Ok(own) => Fingerprint::of(own)? == Fingerprint::of(&next(Some(own.clone()))?)?,
            Err(Absence::Unread(_)) => true,
            Err(_) => next(None)?.is_empty(),
        };
        Ok(is_published && observed == *ledger && observed.tasks(&declaration.scope).is_empty())
    }

    pub async fn observe(&self, ledger: Ledger<E>, declaration: &Declaration<E>) -> Result<Ledger<E>, StateFailure> {
        let reading = self.read(ledger.consumers(declaration)).await;
        ledger.observe(&reading, declaration)
    }

    pub async fn reconcile<F: From<StateFailure>>(
        &self,
        ledger: Ledger<E>,
        declaration: &Declaration<E>,
        save: impl AsyncFn(&Ledger<E>) -> Result<(), F>,
        perform: impl AsyncFnOnce(Vec<Task<E>>) -> Vec<Result<Task<E>, F>>,
    ) -> Result<(Ledger<E>, Vec<F>), F> {
        let offered = self.observe(ledger, declaration).await?;
        save(&offered).await?;
        let own = self.lend(&offered, declaration).await.map(Arc::new).map_err(Absence::from);
        let reading = self.reading(own, offered.consumers(declaration)).await;
        let observed = offered.observe(&reading, declaration)?;
        save(&observed).await?;
        let (performed, failures): (Vec<_>, Vec<_>) = perform(observed.tasks(&declaration.scope)).await.into_iter().partition_result();
        let settled = observed.settle(performed);
        let recorded = async {
            save(&settled).await?;
            self.lend(&settled, declaration).await.map(drop).map_err(F::from)
        };
        let failures = failures.into_iter().chain(recorded.await.err()).collect();
        Ok((settled, failures))
    }

    // --- [BORROWING]

    pub async fn begin(&self, declaration: &Declaration<E>) -> Result<Reading<E>, StateFailure> {
        let mut reading = self.read(declaration.producers()).await;
        loop {
            let announced = self.revise(declaration, |former| Ok(former.announcing(reading.taking(declaration)))).await?;
            reading = self.reading(Ok(Arc::new(announced)), declaration.producers()).await;
            if reading.taking(declaration).iter().all(|((program, contract), used)| reading.used(program, contract).is_some_and(|announced| announced.taken == used.taken)) {
                break Ok(reading);
            }
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use ledger::{Effect, Lease, Ledger, Login, Stage, Task};
pub use publication::{Contract, ContractId, Permit, Use};
pub use reading::{Absence, Connection, Reading, Receipt};
