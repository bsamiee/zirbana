use core::future::{pending, ready};
use core::mem;
use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Weak};

use backon::{ExponentialBuilder, Retryable};
use futures::future::{FutureExt, LocalBoxFuture};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::sleep;

use crate::server::{Resource, Unreleased};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Shared {
    type Key: Clone + Ord;
    type Value: Clone;
    type Error: core::error::Error;

    fn recycle(&self, value: &Self::Value) -> impl Future<Output = Result<Option<Self::Value>, Self::Error>> { ready(Ok(Some(value.clone()))) }

    fn close(&self, _: &Self::Key, _: Option<&Self::Value>) -> impl Future<Output = Result<(), Self::Error>> { ready(Ok(())) }
}

pub impl(self) trait Drain<Error> {
    fn is_settled(&self) -> bool;

    fn expire(&self) -> LocalBoxFuture<'_, !>;

    fn drain(&self) -> LocalBoxFuture<'_, Vec<Error>>;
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
    Unclosed(Option<V>, Option<String>),
}

#[derive(Debug, Clone)]
struct Place<V> {
    members: Weak<()>,
    slot: Arc<AsyncMutex<Slot<V>>>,
}

// --- [POOL]

#[derive(Debug)]
pub struct Pool<S: Shared> {
    shared: S,
    grace: Duration,
    places: Mutex<BTreeMap<S::Key, Place<S::Value>>>,
    vacated: UnboundedSender<(S::Key, Place<S::Value>)>,
    vacancies: Mutex<UnboundedReceiver<(S::Key, Place<S::Value>)>>,
}

impl<S: Shared> Pool<S> {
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
            Slot::Closed | Slot::Unclosed(..) => None,
        };
        let value = match recycled {
            Some(value) => value,
            None => {
                self.close(&membership.key, &mut slot).await?;
                *slot = Slot::Unclosed(None, None);
                open().await?
            }
        };
        *slot = Slot::Open(value.clone());
        Ok(Member { membership, value })
    }

    fn enter(&self, key: S::Key) -> (Membership<'_, S>, Arc<AsyncMutex<Slot<S::Value>>>) {
        let mut places = self.places.lock();
        let place = places.entry(key.clone()).or_insert_with(|| Place { members: Weak::new(), slot: Arc::new(AsyncMutex::new(Slot::Closed)) });
        let members = place.members.upgrade().unwrap_or_default();
        place.members = Arc::downgrade(&members);
        (Membership { pool: self, key, members }, Arc::clone(&place.slot))
    }

    // --- [CLOSING]

    async fn close_vacant(&self, key: &S::Key, Place { members, slot }: &Place<S::Value>) -> Result<(), S::Error> {
        let mut slot = slot.lock().await;
        let is_vacant = self.places.lock().get(key).is_some_and(|place| Weak::ptr_eq(&place.members, members));
        if is_vacant { self.close(key, &mut slot).await } else { Ok(()) }
    }

    async fn close(&self, key: &S::Key, slot: &mut Slot<S::Value>) -> Result<(), S::Error> {
        let left = match mem::replace(slot, Slot::Closed) {
            Slot::Closed => None,
            Slot::Open(value) => Some(Some(value)),
            Slot::Unclosed(value, _) => Some(value),
        };
        if let Some(value) = left {
            *slot = Slot::Unclosed(value.clone(), None);
            let closed = self.shared.close(key, value.as_ref()).await;
            closed.inspect_err(|error| *slot = Slot::Unclosed(value, Some(Report::new(error).to_string())))?;
            *slot = Slot::Closed;
        }
        self.places.lock().extract_if(key..=key, |_, place| place.members.strong_count() == 0).for_each(drop);
        Ok(())
    }

    // --- [STATUS]

    pub fn status(&self) -> BTreeMap<S::Key, Occupancy> {
        let state = |place: &Place<S::Value>| match place.slot.try_lock().as_deref() {
            Err(_) | Ok(Slot::Closed) => State::Changing,
            Ok(Slot::Open(_)) => State::Open,
            Ok(Slot::Unclosed(_, reason)) => State::Unclosed(reason.clone()),
        };
        self.places.lock().iter().map(|(key, place)| (key.clone(), Occupancy { members: place.members.strong_count(), state: state(place) })).collect()
    }
}

impl<S: Shared> Drain<S::Error> for Pool<S> {
    fn is_settled(&self) -> bool { self.status().into_values().all(|occupancy| matches!(occupancy, Occupancy { members: 0, state: State::Unclosed(Some(_)) })) }

    fn expire(&self) -> LocalBoxFuture<'_, !> {
        let vacancies = stream::poll_fn(|context| self.vacancies.lock().poll_recv(context));
        let closing = vacancies.for_each_concurrent(None, async |(key, place)| {
            sleep(self.grace).await;
            let attempts = (|| self.close_vacant(&key, &place)).retry(ExponentialBuilder::new().without_max_times());
            drop(attempts.notify(|error, delay| tracing::warn!(error = %Report::new(error), ?delay, "could not close a shared resource, so it is tried again")).await);
        });
        closing.then(|()| pending()).boxed_local()
    }

    fn drain(&self) -> LocalBoxFuture<'_, Vec<S::Error>> {
        let places = self.places.lock().iter().map(|(key, place)| (key.clone(), Arc::clone(&place.slot))).collect::<Vec<_>>();
        let closing = stream::iter(places).map(async |(key, slot)| self.close(&key, &mut *slot.lock().await).await.err());
        closing.buffer_unordered(usize::MAX).filter_map(ready).collect().boxed_local()
    }
}

// --- [MEMBERS]

#[derive(derive_more::Debug)]
struct Membership<'pool, S: Shared> {
    #[debug(skip)]
    pool: &'pool Pool<S>,
    key: S::Key,
    members: Arc<()>,
}

impl<S: Shared> Drop for Membership<'_, S> {
    fn drop(&mut self) {
        let Self { pool, key, members } = self;
        let places = pool.places.lock();
        drop(mem::take(members));
        let vacated = places.get(key).filter(|place| place.members.strong_count() == 0);
        vacated.into_iter().for_each(|place| drop(pool.vacated.send((key.clone(), place.clone()))));
    }
}

#[derive(derive_more::Debug)]
pub struct Member<'pool, S: Shared> {
    membership: Membership<'pool, S>,
    value: S::Value,
}

impl<S: Shared> Member<'_, S> {
    pub const fn key(&self) -> &S::Key { &self.membership.key }

    pub async fn leave(self) -> Result<(), S::Error> {
        let (pool, key) = (self.membership.pool, self.membership.key.clone());
        drop(self);
        let vacated = pool.places.lock().get(&key).filter(|place| place.members.strong_count() == 0).cloned();
        match vacated {
            Some(place) => pool.close_vacant(&key, &place).await,
            None => Ok(()),
        }
    }
}

impl<S: Shared> Deref for Member<'_, S> {
    type Target = S::Value;

    fn deref(&self) -> &S::Value { &self.value }
}

impl<S: Shared> Resource for Member<'_, S> {
    type Action = !;
    type Error = S::Error;

    async fn perform(&mut self, action: !) -> Result<(), S::Error> { match action {} }

    async fn release(self) -> Result<(), Unreleased<Self, S::Error>> { Ok(()) }
}
