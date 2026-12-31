use core::{marker::PhantomData, time::Duration};
use std::collections::BTreeMap;

use futures::{Stream, StreamExt};
use jiff::Timestamp;

use crate::claim::Attempt;
use crate::encryption::{Readers, Seal};
use crate::errors::StateFailure;
use crate::head::Head;
use crate::object::Revision;
use crate::partition::{DOCUMENTS, Partition};
use crate::records::Value;
use crate::scope::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("{place}")]
pub struct Document<T> {
    place: Partition,
    value: PhantomData<fn() -> T>,
}

impl<T> Clone for Document<T> {
    fn clone(&self) -> Self { Self { place: self.place.clone(), value: PhantomData } }
}

impl<T: Value> Document<T> {
    pub async fn read(&self) -> Result<Option<T>, StateFailure> { Ok(self.read_dated().await?.map(|(_, value)| value)) }

    pub async fn read_dated(&self) -> Result<Option<(Timestamp, T)>, StateFailure> {
        let Some((stored, head)) = self.place.head().read().await?.filter(|(_, head)| !head.is_removed()) else { return Ok(None) };
        Ok(self.value(&head)?.map(|value| (stored.modified, value)))
    }

    fn value(&self, head: &Head) -> Result<Option<T>, StateFailure> {
        self.place.require_active(head)?;
        let value = self.place.value(head, &Seal::of(head.vault.as_ref(), self.place.key.as_deref())?)?;
        value.map(|value| self.decode(&value)).transpose()
    }

    // --- [CHANGES]

    pub async fn write(&self, value: &T) -> Result<(), StateFailure> {
        let next = serde_json::to_value(value)?;
        self.replace(|_| Ok((next.clone(), ()))).await
    }

    pub async fn revise<R>(&self, derive: impl Fn(Option<T>) -> (T, R)) -> Result<R, StateFailure> { self.try_revise(|value| Ok(derive(value))).await }

    pub async fn try_revise<R, E: From<StateFailure>>(&self, derive: impl Fn(Option<T>) -> Result<(T, R), E>) -> Result<R, E> {
        let deriving = self.replace(|current| {
            let (next, result) = derive(current.map(|value| self.decode(value)).transpose()?)?;
            Ok((serde_json::to_value(next).map_err(StateFailure::from)?, result))
        });
        deriving.await
    }

    async fn replace<R, E: From<StateFailure>>(&self, derive: impl Fn(Option<&serde_json::Value>) -> Result<(serde_json::Value, R), E>) -> Result<R, E> {
        let (place, attempt) = (&self.place, Attempt::new(&self.place, &[]));
        let replacing = place.change(async |head: Option<Head>| {
            let Some(head) = place.active(head)? else {
                attempt.free_ancestors().await?;
                return Ok(Revision::Continue(Head::new()));
            };
            let present = Seal::of(head.vault.as_ref(), place.key.as_deref())?;
            let is_settled = !head.is_blank() && (place.key.is_none() || head.vault.is_some());
            let admitted = if is_settled { Some(present.clone()) } else { attempt.admitted(&head, true).await? };
            let Some(seal) = admitted else { return Ok(Revision::Outdated) };
            let current = place.value(&head, &present)?;
            let (next, result) = derive(current.as_ref())?;
            if current.as_ref() == Some(&next) && seal.vault() == head.vault.as_ref() {
                return Ok(Revision::Keep(result));
            }
            Ok(Revision::Replace(Head { vault: seal.vault().cloned(), contents: Some(place.sealed(next, &seal)?), ..head }, result))
        });
        replacing.await
    }

    pub async fn share(&self, readers: &Readers) -> Result<(), StateFailure> {
        self.place.require_reader(readers)?;
        Attempt::new(&self.place, &[]).free_ancestors().await?;
        self.place.reseal(readers, true, None).await
    }

    pub async fn remove(&self) -> Result<(), StateFailure> { self.place.erase(async |head: &Head| self.place.require_active(head).map(|()| true)).await.map(drop) }

    pub fn changes(&self, interval: Duration) -> impl Stream<Item = Result<Option<T>, StateFailure>> + Send + use<T> {
        let document = self.clone();
        self.place.heads(&Scope::default(), interval).map(move |head| head?.map_or(Ok(None), |head| document.value(&head)))
    }

    fn decode(&self, value: &serde_json::Value) -> Result<T, StateFailure> { serde_path_to_error::deserialize(value).map_err(|source| StateFailure::unread(&self.place, source)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    pub fn document<T>(&self, name: &str) -> Document<T> { Document { place: self.at(self.folder(DOCUMENTS)).child(name), value: PhantomData } }

    pub async fn documents<T>(&self) -> Result<BTreeMap<String, Document<T>>, StateFailure> {
        let folders = self.store.folders(&self.folder(DOCUMENTS)).await?;
        Ok(folders.into_iter().map(|root| self.at(root)).map(|place| (place.name(), Document { place, value: PhantomData })).collect())
    }
}
