use core::{marker::PhantomData, time::Duration};
use std::collections::BTreeMap;

use futures::Stream;
use jiff::Timestamp;

use crate::encryption::{Readers, Seal};
use crate::errors::StateFailure;
use crate::head::Head;
use crate::object::Revision;
use crate::partition::Partition;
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
        let Some((stored, head)) = self.place.stored_head().await? else { return Ok(None) };
        let head = self.place.active(head)?;
        let value = self.place.value(&head, &Seal::of(head.vault.as_ref(), self.place.key.as_deref())?)?;
        value.map(|value| self.decode(&value).map(|value| (stored.modified, value))).transpose()
    }

    pub async fn revise<R, E: From<StateFailure>>(&self, derive: impl Fn(Option<T>) -> Result<(T, R), E>) -> Result<R, E> {
        let (place, mut is_proven) = (&self.place, false);
        let revising = place.change(async |head: Option<&Head>| {
            let Some(head) = head else { return Ok(Revision::Continue(Head::new().into())) };
            let head = place.active(head.clone())?;
            let seal = Seal::of(head.vault.as_ref(), place.key.as_deref())?;
            let is_unsealed = place.key.is_some() && head.vault.is_none();
            let next_seal = if is_unsealed || head.stage.is_blank() {
                let Some(above) = place.surveyed(&head, None, &mut is_proven).await? else { return Ok(Revision::Outdated) };
                if is_unsealed { Seal::create(place.inherited(above).await?)? } else { seal.clone() }
            } else {
                seal.clone()
            };
            let current = place.value(&head, &seal)?;
            let (next, result) = derive(current.as_ref().map(|value| self.decode(value)).transpose()?)?;
            let next = serde_json::to_value(next).map_err(StateFailure::from)?;
            if current.as_ref() == Some(&next) && next_seal.vault() == head.vault.as_ref() {
                return Ok(Revision::Keep(result));
            }
            let contents = place.sealed(next, &next_seal)?;
            Ok(Revision::Replace(Head { vault: next_seal.vault().cloned(), ..head.holding(contents) }.into(), result))
        });
        revising.await
    }

    pub async fn share(&self, readers: &Readers) -> Result<(), StateFailure> {
        self.place.require_reader(readers)?;
        self.place.free_ancestors(None).await?;
        self.place.reseal(readers, true, None).await
    }

    pub async fn remove(&self) -> Result<(), StateFailure> { self.place.erase(async |head: &Head| self.place.active(head.clone()).map(|_| true)).await.map(drop) }

    pub fn changes(&self, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<T> { self.place.changes(&Scope::default(), interval) }

    fn decode(&self, value: &serde_json::Value) -> Result<T, StateFailure> { serde_path_to_error::deserialize(value).map_err(|source| StateFailure::unread(&self.place, source)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    pub fn document<T>(&self, name: &str) -> Document<T> { Document { place: self.document_place(name), value: PhantomData } }

    pub async fn documents<T>(&self) -> Result<BTreeMap<String, Document<T>>, StateFailure> {
        let folders = self.store.folders(&self.document_folder()).await?;
        Ok(folders.into_iter().map(|root| self.at(root)).map(|place| (place.name(), Document { place, value: PhantomData })).collect())
    }
}
