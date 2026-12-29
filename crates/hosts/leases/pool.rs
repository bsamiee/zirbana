use core::future::{pending, ready};
use core::mem;
use core::num::NonZero;
use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Report;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::sleep;
use tokio_util::sync::{CancellationToken, DropGuard};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Shared {
    type Key: Clone + Ord;
    type Value: Clone;
    type Error: core::error::Error;

    fn recycle(&self, value: &Self::Value) -> impl Future<Output = Result<Option<Self::Value>, Self::Error>> { ready(Ok(Some(value.clone()))) }

    fn close(&self, key: &Self::Key) -> impl Future<Output = Result<(), Self::Error>>;
}

// --- [STATUS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Occupancy {
    pub members: usize,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Changing,
    Open,
    Unclosed(Option<String>),
}

// --- [PLACES]

#[derive(Debug)]
enum Slot<V> {
    Closed,
    Open(V),
    Unclosed(Option<String>),
}

#[derive(Debug)]
enum Tenure {
    Occupied(NonZero<usize>),
    Vacant(DropGuard),
}

impl Tenure {
    const fn members(&self) -> usize {
        match self {
            Self::Occupied(members) => members.get(),
            Self::Vacant(_) => 0,
        }
    }

    const fn joined(&self) -> Self { Self::Occupied(NonZero::<usize>::MIN.saturating_add(self.members())) }

    fn left(&self) -> Self { NonZero::new(self.members().saturating_sub(1)).map_or_else(|| Self::Vacant(CancellationToken::new().drop_guard()), Self::Occupied) }
}

#[derive(Debug)]
struct Place<V> {
    tenure: Tenure,
    slot: Arc<AsyncMutex<Slot<V>>>,
}

impl<V> Place<V> {
    fn vacancy<K>(&self, key: K) -> Option<Vacancy<K, V>> {
        match &self.tenure {
            Tenure::Occupied(_) => None,
            Tenure::Vacant(ended) => Some(Vacancy { key, slot: Arc::clone(&self.slot), ended: ended.token().clone() }),
        }
    }
}

struct Vacancy<K, V> {
    key: K,
    slot: Arc<AsyncMutex<Slot<V>>>,
    ended: CancellationToken,
}

// --- [POOL]

#[derive(Debug)]
pub struct Pool<S: Shared> {
    shared: S,
    grace: Duration,
    places: Mutex<BTreeMap<S::Key, Place<S::Value>>>,
    vacated: UnboundedSender<Vacancy<S::Key, S::Value>>,
    vacancies: Mutex<UnboundedReceiver<Vacancy<S::Key, S::Value>>>,
}

impl<S: Shared> Pool<S> {
    #[must_use]
    pub fn new(shared: S, grace: Duration) -> Self {
        let (vacated, vacancies) = unbounded_channel();
        Self { shared, grace, places: Mutex::new(BTreeMap::new()), vacated, vacancies: Mutex::new(vacancies) }
    }

    pub const fn shared(&self) -> &S { &self.shared }

    pub async fn join(&self, key: S::Key, open: impl AsyncFnOnce() -> Result<S::Value, S::Error>) -> Result<Member<'_, S>, S::Error> {
        let (membership, slot) = self.enter(key);
        let mut slot = slot.lock().await;
        let recycled = match &*slot {
            Slot::Open(value) => self.shared.recycle(value).await?,
            Slot::Closed | Slot::Unclosed(_) => None,
        };
        let value = match recycled {
            Some(value) => value,
            None => {
                self.close(&membership.key, &mut slot).await?;
                *slot = Slot::Unclosed(None);
                open().await?
            }
        };
        *slot = Slot::Open(value.clone());
        Ok(Member { membership, value })
    }

    fn enter(&self, key: S::Key) -> (Membership<'_, S>, Arc<AsyncMutex<Slot<S::Value>>>) {
        let mut places = self.places.lock();
        let place = places
            .entry(key.clone())
            .and_modify(|place| place.tenure = place.tenure.joined())
            .or_insert_with(|| Place { tenure: Tenure::Occupied(NonZero::<usize>::MIN), slot: Arc::new(AsyncMutex::new(Slot::Closed)) });
        (Membership { pool: self, key }, Arc::clone(&place.slot))
    }

    // --- [CLOSING]

    pub async fn expire(&self) -> ! {
        let vacancies = stream::poll_fn(|context| self.vacancies.lock().poll_recv(context));
        let closing = vacancies.for_each_concurrent(None, async |vacancy| {
            if vacancy.ended.run_until_cancelled(sleep(self.grace)).await.is_some() {
                let attempts = (|| self.close_vacant(&vacancy)).retry(ExponentialBuilder::new().without_max_times());
                drop(attempts.notify(|error, delay| tracing::warn!(error = %Report::new(error), ?delay, "could not close a shared resource, so it is tried again")).await);
            }
        });
        closing.await;
        pending().await
    }

    pub async fn drain(&self) -> Vec<S::Error> {
        let places = mem::take(&mut *self.places.lock());
        let closing = stream::iter(places).map(async |(key, Place { slot, .. })| self.close(&key, &mut *slot.lock().await).await.err());
        closing.buffer_unordered(usize::MAX).filter_map(ready).collect().await
    }

    async fn close_vacant(&self, Vacancy { key, slot, ended }: &Vacancy<S::Key, S::Value>) -> Result<(), S::Error> {
        let mut slot = slot.lock().await;
        if ended.is_cancelled() { Ok(()) } else { self.close(key, &mut slot).await }
    }

    async fn close(&self, key: &S::Key, slot: &mut Slot<S::Value>) -> Result<(), S::Error> {
        match slot {
            Slot::Closed => (),
            Slot::Open(_) | Slot::Unclosed(_) => {
                *slot = Slot::Unclosed(None);
                self.shared.close(key).await.inspect_err(|error| *slot = Slot::Unclosed(Some(Report::new(error).to_string())))?;
                *slot = Slot::Closed;
            }
        }
        match self.places.lock().entry(key.clone()) {
            Entry::Occupied(place) if matches!(place.get().tenure, Tenure::Vacant(_)) => drop(place.remove()),
            Entry::Occupied(_) | Entry::Vacant(_) => (),
        }
        Ok(())
    }

    // --- [STATUS]

    #[must_use]
    pub fn is_settled(&self) -> bool { self.status().into_values().all(|occupancy| matches!(occupancy, Occupancy { members: 0, state: State::Unclosed(Some(_)) })) }

    #[must_use]
    pub fn status(&self) -> BTreeMap<S::Key, Occupancy> {
        let state = |place: &Place<S::Value>| match place.slot.try_lock().as_deref() {
            Err(_) | Ok(Slot::Closed) => State::Changing,
            Ok(Slot::Open(_)) => State::Open,
            Ok(Slot::Unclosed(reason)) => State::Unclosed(reason.clone()),
        };
        self.places.lock().iter().map(|(key, place)| (key.clone(), Occupancy { members: place.tenure.members(), state: state(place) })).collect()
    }
}

// --- [MEMBERS]

#[derive(derive_more::Debug)]
struct Membership<'pool, S: Shared> {
    #[debug(skip)]
    pool: &'pool Pool<S>,
    key: S::Key,
}

impl<S: Shared> Drop for Membership<'_, S> {
    fn drop(&mut self) {
        let Self { pool, key } = self;
        if let Some(place) = pool.places.lock().get_mut(key) {
            place.tenure = place.tenure.left();
            place.vacancy(key.clone()).into_iter().for_each(|vacancy| drop(pool.vacated.send(vacancy)));
        }
    }
}

#[derive(derive_more::Debug)]
pub struct Member<'pool, S: Shared> {
    membership: Membership<'pool, S>,
    value: S::Value,
}

impl<S: Shared> Member<'_, S> {
    #[must_use]
    pub const fn key(&self) -> &S::Key { &self.membership.key }

    pub async fn leave(self) -> Result<(), S::Error> {
        let (pool, key) = (self.membership.pool, self.membership.key.clone());
        drop(self);
        let vacancy = pool.places.lock().get(&key).and_then(|place| place.vacancy(key.clone()));
        match vacancy {
            Some(vacancy) => pool.close_vacant(&vacancy).await,
            None => Ok(()),
        }
    }
}

impl<S: Shared> Deref for Member<'_, S> {
    type Target = S::Value;

    fn deref(&self) -> &S::Value { &self.value }
}
