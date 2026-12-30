use core::fmt::{self, Debug};
use core::iter::Sum;
use core::{num::Saturating, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::stream::{self, Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;

use self::publication::Publication;
use self::reading::Answer;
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

pub trait Exchange: Clone + Debug + PartialEq + Send + Sync + 'static {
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

// --- [LENDING]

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

#[derive(Debug, Clone)]
pub struct Lending<E: Exchange> {
    pub scope: Scope,
    pub offers: Vec<Offer<E>>,
    pub homes: BTreeMap<E::Address, Home<E>>,
}

// --- [BORROWING]

#[derive(Debug, Clone)]
pub struct Borrowing<E: Exchange> {
    pub scope: Scope,
    pub uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>>,
}

impl<E: Exchange> Borrowing<E> {
    fn owned(&self) -> impl Iterator<Item = (&(E::Address, ContractId<E::Environment>), &Use<E>)> { self.uses.iter().filter(|((program, _), _)| self.scope.writes(program)) }

    fn producers(&self) -> BTreeSet<E::Environment> { self.owned().map(|((_, contract), _)| contract.producer.clone()).collect() }
}

// --- [PARTICIPANTS]

#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
#[derive(Clone)]
pub struct Participant<E: Exchange> {
    pub environment: E::Environment,
    pub readers: Option<Readers>,
    pub exchange: Partition,
    pub hosts: BTreeMap<E::Target, Option<E::Host>> = BTreeMap::new(),
    pub renames: Option<Arc<dyn Fn(&E::Address) -> E::Address + Send + Sync>> = None,
}

impl<E: Exchange> Debug for Participant<E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, readers, exchange, hosts, .. } = self;
        out.debug_struct("Participant").field("environment", environment).field("readers", readers).field("exchange", exchange).field("hosts", hosts).finish_non_exhaustive()
    }
}

impl<E: Exchange> Participant<E> {
    // --- [READING]

    pub async fn read(&self, others: impl IntoIterator<Item = E::Environment>) -> Reading<E> {
        let own = self.answer(&self.environment).await;
        self.reading(own, others.into_iter().collect()).await
    }

    pub fn changes<Others: IntoIterator<Item = E::Environment>>(&self, others: Others, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<E, Others> {
        stream::select_all(others.into_iter().map(|other| self.document(&other).changes(interval).boxed()).collect::<Vec<_>>())
    }

    async fn reading(&self, own: Answer<E>, others: BTreeSet<E::Environment>) -> Reading<E> { Reading { participant: self.clone(), own, others: self.answers(others).await, at: Timestamp::now() } }

    async fn answers(&self, of: BTreeSet<E::Environment>) -> BTreeMap<E::Environment, Answer<E>> {
        let asking = stream::iter(of.into_iter().filter(|of| *of != self.environment)).map(async |of| {
            let answer = self.answer(&of).await;
            (of, answer)
        });
        asking.buffer_unordered(MAX_CONCURRENT_REQUESTS).collect().await
    }

    async fn answer(&self, of: &E::Environment) -> Answer<E> {
        match self.document(of).read().await {
            Ok(Some(publication)) if *of == self.environment => Answer::Published(Arc::new(self.renamed(publication))),
            Ok(Some(publication)) => Answer::Published(Arc::new(publication)),
            Ok(None) => Answer::Absent,
            Err(failure) => Answer::Unread(Arc::new(failure)),
        }
    }

    // --- [PUBLISHING]

    pub async fn publish(&self, borrowing: &Borrowing<E>) -> Result<(), StateFailure> { self.revise(&borrowing.scope, |former| Ok(former.using(borrowing))).await.map(drop) }

    pub async fn share(&self) -> Result<(), StateFailure> { self.revise(&Scope::default(), Ok).await.map(drop) }

    pub async fn resupply(&self, supply: impl Fn(&E::Address, &E::Supply) -> Option<E::Supply>) -> Result<(), StateFailure> {
        self.revise(&Scope::default(), |former| Ok(former.resupplied(&supply))).await.map(drop)
    }

    async fn lend(&self, ledger: &Ledger<E>, lending: &Lending<E>) -> Result<Publication<E>, StateFailure> { self.revise(&lending.scope, |former| ledger.publication(former, lending)).await }

    async fn revise(&self, scope: &Scope, change: impl Fn(Publication<E>) -> Result<Publication<E>, StateFailure>) -> Result<Publication<E>, StateFailure> {
        let document = self.document(&self.environment);
        let next = |former: Option<Publication<E>>| self.presented(former, scope, &change);
        match document.read().await? {
            None if next(None)?.is_empty() => Ok(Publication::default()),
            Some(_) | None => document.revise(|former| next(former).map(|next| (next.clone(), next))).await,
        }
    }

    fn presented(&self, former: Option<Publication<E>>, scope: &Scope, change: impl Fn(Publication<E>) -> Result<Publication<E>, StateFailure>) -> Result<Publication<E>, StateFailure> {
        let next = change(former.map_or_default(|former| self.renamed(former)))?;
        let is_used = |target: &E::Target| next.uses.values().any(|used| used.on.contains(target));
        let published = next.hosts.iter().filter(|(target, _)| !scope.writes(*target) || self.hosts.contains_key(*target) || is_used(target));
        let observed = self.hosts.iter().filter_map(|(target, host)| Some((target, host.as_ref()?)));
        let hosts = published.chain(observed).map(|(target, host)| (target.clone(), host.clone())).collect();
        Ok(Publication { readers: self.readers.clone(), hosts, ..next })
    }

    fn renamed(&self, publication: Publication<E>) -> Publication<E> {
        match &self.renames {
            Some(current) => publication.renamed(&**current),
            None => publication,
        }
    }

    fn document(&self, of: &E::Environment) -> Document<Publication<E>> { Partition { key: None, ..self.exchange.clone() }.document(&of.to_string()) }

    // --- [LENDING]

    pub async fn observe(&self, ledger: Ledger<E>, lending: &Lending<E>) -> Result<Ledger<E>, StateFailure> {
        let reading = self.read(ledger.consumers(lending)).await;
        ledger.observe(&reading, lending)
    }

    pub async fn is_reconciled(&self, ledger: &Ledger<E>, lending: &Lending<E>) -> Result<bool, StateFailure> {
        let reading = self.read(ledger.consumers(lending)).await;
        let observed = ledger.clone().observe(&reading, lending)?;
        let next = |former: Option<Publication<E>>| self.presented(former, &lending.scope, |former| observed.publication(former, lending));
        let is_published = match &reading.own {
            Answer::Published(own) => Fingerprint::of(&**own)? == Fingerprint::of(&next(Some(Publication::clone(own)))?)?,
            Answer::Absent => next(None)?.is_empty(),
            Answer::Unread(_) => true,
        };
        Ok(is_published && observed == *ledger && observed.tasks(&lending.scope).is_empty())
    }

    pub async fn reconcile<F: From<StateFailure>>(
        &self,
        ledger: Ledger<E>,
        lending: &Lending<E>,
        save: impl AsyncFn(&Ledger<E>) -> Result<(), F>,
        perform: impl AsyncFnOnce(Vec<Task<E>>) -> Vec<Result<Task<E>, F>>,
    ) -> Result<(Ledger<E>, Vec<F>), F> {
        let offered = self.observe(ledger, lending).await?;
        save(&offered).await?;
        let own = self.lend(&offered, lending).await.map_or_else(|failure| Answer::Unread(Arc::new(failure)), |published| Answer::Published(Arc::new(published)));
        let reading = self.reading(own, offered.consumers(lending)).await;
        let observed = offered.observe(&reading, lending)?;
        save(&observed).await?;
        let (performed, failures): (Vec<_>, Vec<_>) = perform(observed.tasks(&lending.scope)).await.into_iter().partition_result();
        let settled = observed.settle(performed);
        let recorded = async {
            save(&settled).await?;
            self.lend(&settled, lending).await.map(drop).map_err(F::from)
        };
        let failures = failures.into_iter().chain(recorded.await.err()).collect();
        Ok((settled, failures))
    }

    // --- [BORROWING]

    pub async fn begin(&self, borrowing: &Borrowing<E>) -> Result<Announcement<E>, StateFailure> {
        let mut reading = self.read(borrowing.producers()).await;
        loop {
            let announced = self.revise(&borrowing.scope, |former| Ok(former.announcing(reading.taking(borrowing)))).await?;
            reading = self.reading(Answer::Published(Arc::new(announced)), borrowing.producers()).await;
            if reading.announces(borrowing) {
                break Ok(Announcement(reading));
            }
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use ledger::{Effect, Grant, Lease, Ledger, Login, Permit, Stage, Task};
pub use publication::{Admission, Contract, ContractId, Holding, Issued, Use};
pub use reading::{Absence, Announcement, Connection, Import, Reading, Receipt, Refusal};
