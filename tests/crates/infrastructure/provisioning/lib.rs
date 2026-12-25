#![feature(nonpoison_mutex, sync_nonpoison)]

use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use serde_json::json;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Submission};
use zirbana_faults::Line;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
#[debug("Cloud")]
pub struct Cloud<T: Resource> {
    pub replay: Replay,
    replies: Duration,
    finishes: Duration,
    made: fn(T::Request<'_>) -> T,
    changed: fn(&T, &T::Change<'_>) -> Result<T, Refusal>,
    held: Arc<Mutex<Held<T>>>,
    line: Arc<Line>,
}

struct Held<T> {
    objects: BTreeMap<String, (Observation<T>, Instant)>,
    sent: Vec<Instant>,
    unreadable: Option<Refusal>,
    unwritable: Option<Refusal>,
    fate: Option<(Progress, bool)>,
    looks: Option<usize>,
}

impl<T: Resource + Clone> Clone for Cloud<T> {
    fn clone(&self) -> Self { Self { held: Arc::clone(&self.held), line: Arc::clone(&self.line), ..*self } }
}

impl<T: Resource + Clone> Cloud<T> {
    #[must_use]
    pub fn new(replay: Replay, made: fn(T::Request<'_>) -> T, changed: fn(&T, &T::Change<'_>) -> Result<T, Refusal>) -> Self {
        let held = Held { objects: BTreeMap::new(), sent: Vec::new(), unreadable: None, unwritable: None, fate: None, looks: None };
        Self { replay, replies: Duration::ZERO, finishes: Duration::ZERO, made, changed, held: Arc::new(Mutex::new(held)), line: Arc::new(Line::intact()) }
    }

    #[must_use]
    pub fn behind(&self, line: &Arc<Line>) -> Self { Self { line: Arc::clone(line), ..self.clone() } }

    #[must_use]
    pub fn slowed(&self, replies: Duration, finishes: Duration) -> Self { Self { replies, finishes, ..self.clone() } }

    #[must_use]
    pub fn objects(&self) -> Vec<Observation<T>> { self.held().objects.values().map(|(found, finished)| Observation { ready: found.failure.is_none() && Instant::now() >= *finished, ..found.clone() }).collect() }

    #[must_use]
    pub fn sent(&self) -> Vec<Instant> { self.held().sent.clone() }

    pub fn refuse_reads(&self, refusal: impl Into<Option<Refusal>>) { self.held().unreadable = refusal.into(); }

    pub fn refuse_changes(&self, refusal: impl Into<Option<Refusal>>) { self.held().unwritable = refusal.into(); }

    pub fn end_operations(&self, fate: Progress, takes_effect: bool) { self.held().fate = Some((fate, takes_effect)); }

    pub fn vanish_after(&self, looks: usize) { self.held().looks = Some(looks); }

    pub fn alter(&self, id: &str, change: impl FnOnce(&mut Observation<T>)) {
        if let Some((found, _)) = self.held().objects.get_mut(id) {
            change(found);
        }
    }

    pub fn place(&self, observed: T, owner: Option<Owner>) -> Recorded {
        let mut held = self.held();
        let id = format!("object-{}", held.objects.len() + 1);
        let found = Observation::new(id.clone(), format!("{id}-first"), owner, true, observed);
        let recorded = Recorded { identity: found.identity.clone(), owner: found.owning_request() };
        held.objects.insert(id, (found, Instant::now()));
        recorded
    }

    fn held(&self) -> MutexGuard<'_, Held<T>> { self.held.lock() }

    async fn send<U: Send>(&self, effect: impl FnOnce() -> Result<U, Refusal> + Send) -> Result<(Option<U>, Option<Operation>), ProviderError> {
        let (takes_effect, order) = {
            let mut held = self.held();
            held.unwritable.map_or(Ok(()), |refusal| Err(Provider::Digitalocean.refuse("the order", refusal)))?;
            held.sent.push(Instant::now());
            let order = (held.fate.is_some() || !self.finishes.is_zero()).then(|| Operation::new(Provider::Digitalocean, json!(held.sent.len() - 1)));
            (held.fate.as_ref().is_none_or(|(_, takes_effect)| *takes_effect), order)
        };
        let sending = async {
            let done = takes_effect.then(effect).transpose().map_err(|refusal| Provider::Digitalocean.refuse("the order", refusal))?;
            OptionFuture::from((!self.replies.is_zero()).then(|| sleep(self.replies))).await;
            Ok((done, order))
        };
        self.line.call(sending, || lost().unconfirmed()).await
    }

    // --- [ANSWERS]

    pub fn list(&self) -> Discovery<'_, T> {
        let reading = async {
            let unreadable = self.held().unreadable;
            unreadable.map_or(Ok(()), |refusal| Err(Provider::Digitalocean.refuse("the listing", refusal)))?;
            let (found, mut held) = (self.objects(), self.held());
            held.looks = held.looks.map(|left| left.saturating_sub(1));
            if held.looks == Some(0) {
                held.objects.clear();
            }
            Ok(found)
        };
        let listing = self.line.call(reading, lost);
        stream::once(listing).map_ok(|found| stream::iter(found.into_iter().map(Ok))).try_flatten().boxed()
    }

    pub async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let order = || {
            let known = self.objects().into_iter().find(|found| found.is_owned_by(owner) && !matches!(self.replay, Replay::Mark | Replay::Never));
            let id = known.map_or_else(|| self.place((self.made)(request), Some(Owner::Request(owner))).identity.id, |found| found.identity.id);
            let mut held = self.held();
            let reason = if let Some((Progress::Failed { reason }, _)) = &held.fate { Some(reason.clone()) } else { None };
            if let Some((found, finished)) = held.objects.get_mut(&id) {
                (found.failure, *finished) = (reason, Instant::now() + self.replies + self.finishes);
            }
            Ok(id)
        };
        self.send(order).await.map(|(id, operation)| Submission { id, operation })
    }

    pub async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let marking = || {
            self.alter(&found.identity.id, |held| held.owner = Some(Owner::Request(owner)));
            Ok(())
        };
        self.send(marking).await.map(|(_, operation)| operation)
    }

    pub async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>) -> Result<Option<Operation>, ProviderError> {
        self.send(|| (self.changed)(&found.observed, change).map(|observed| self.alter(&found.identity.id, |held| held.observed = observed))).await.map(|(_, operation)| operation)
    }

    pub async fn delete(&self, found: &Observation<T>) -> Result<Option<Operation>, ProviderError> { self.send(|| Ok(self.held().objects.remove(&found.identity.id))).await.map(|(_, operation)| operation) }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let asking = async {
            let order = operation.receipt::<usize>(Provider::Digitalocean)?;
            let held = self.held();
            let left = held.sent.get(order).map_or(Duration::ZERO, |sent| (*sent + self.replies + self.finishes).saturating_duration_since(Instant::now()));
            Ok(held.fate.as_ref().map_or_else(|| if left.is_zero() { Progress::Finished } else { Progress::Pending { after: Some(left) } }, |(fate, _)| fate.clone()))
        };
        self.line.call(asking, lost).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[macro_export]
macro_rules! supplies {
    ($supplier:ident of $resource:ty) => {
        #[derive(Debug, Clone)]
        struct $supplier($crate::Cloud<$resource>);

        #[async_trait]
        impl Scope for $supplier {
            fn provider(&self) -> Provider { Provider::Digitalocean }

            async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

            async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }
        }

        #[async_trait]
        impl Supplier<$resource> for $supplier {
            fn list(&self) -> Discovery<'_, $resource> { self.0.list() }

            fn replay(&self) -> Replay { self.0.replay }

            async fn create(&self, request: <$resource as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
                self.0.create(request, owner).await
            }

            async fn mark(&self, found: &Observation<$resource>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
                self.0.mark(found, owner).await
            }

            async fn apply(
                &self,
                found: &Observation<$resource>,
                change: &<$resource as Resource>::Change<'_>,
                _: Uuid,
            ) -> Result<Option<Operation>, ProviderError> {
                self.0.apply(found, change).await
            }

            async fn delete(&self, found: &Observation<$resource>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
                self.0.delete(found).await
            }
        }
    };
}

fn lost() -> ProviderError { Provider::Digitalocean.refuse("the request", "its reply was lost") }
