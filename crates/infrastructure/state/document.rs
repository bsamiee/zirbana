use core::{marker::PhantomData, mem, time::Duration};
use std::sync::Arc;

use futures::Stream;
use jiff::Timestamp;
use object_store::{UpdateVersion, path::Path};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use uuid::Uuid;

use crate::changes::{Versioned, changes};
use crate::encryption::{Readers, Seal, Vault};
use crate::object::{Object, Revision};
use crate::partition::Partition;
use crate::store::{Since, Store, decode, require_conditional_writes};
use crate::{errors::StateFailure, records::Value};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Contents {
    Reserved,
    Plain(serde_json::Value),
    Sealed {
        vault: Vault,
        #[serde_as(as = "Base64")]
        value: Vec<u8>,
    },
    Moved {
        to: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub arrival: Option<Uuid>,
    pub contents: Contents,
}

impl From<Contents> for Entry {
    fn from(contents: Contents) -> Self { Self { arrival: None, contents } }
}

impl Entry {
    const fn follows_ancestors(&self) -> bool { self.arrival.is_some() || matches!(self.contents, Contents::Reserved) }
}

#[derive(Debug, derive_more::Display)]
#[display("{place}")]
pub struct Document<T> {
    pub(crate) place: Partition,
    value: PhantomData<fn() -> T>,
}

impl<T> Clone for Document<T> {
    fn clone(&self) -> Self { Self { place: self.place.clone(), value: PhantomData } }
}

impl<T: Value> Document<T> {
    pub async fn read(&self) -> Result<Option<T>, StateFailure> { Ok(self.read_dated().await?.map(|(_, value)| value)) }

    pub async fn read_dated(&self) -> Result<Option<(Timestamp, T)>, StateFailure> {
        let Some((stored, entry)) = self.object().read().await? else { return Ok(None) };
        if entry.arrival.is_some() {
            self.place.ancestors().await?;
        }
        let value = self.open(&entry.contents)?;
        value.map(|value| self.decode(&value).map(|value| (stored.modified, value))).transpose()
    }

    pub async fn revise<R, E: From<StateFailure>>(&self, derive: impl Fn(Option<T>) -> Result<(T, R), E>) -> Result<R, E> {
        let (object, mut is_proven) = (self.object(), false);
        let revising = object.revise(async |entry: Option<&Entry>| {
            let Some(entry) = entry else { return Ok(Revision::Continue(Contents::Reserved.into())) };
            if entry.follows_ancestors() {
                let has_state_above = !self.place.require_free_ancestors(None).await?.is_empty();
                if !has_state_above && !mem::replace(&mut is_proven, true) {
                    self.require_conditional_writes().await?;
                    return Ok(Revision::Outdated);
                }
            }
            let current = self.open(&entry.contents)?;
            let (next, result) = derive(current.as_ref().map(|value| self.decode(value)).transpose()?)?;
            let next = serde_json::to_value(next).map_err(StateFailure::from)?;
            let (is_sealed, readers) = match &entry.contents {
                Contents::Sealed { vault, .. } => (true, Some(vault.clone().verify_reader(self.place.key.as_deref())?)),
                Contents::Reserved | Contents::Plain(_) | Contents::Moved { .. } => (false, self.place.inherited_readers().await?),
            };
            if matches!(entry.contents, Contents::Plain(_)) && readers.is_some() {
                self.place.require_free_ancestors(None).await?;
            }
            Ok(if current.as_ref() == Some(&next) && is_sealed == readers.is_some() { Revision::Keep(result) } else { Revision::Replace(self.seal(next, readers)?.into(), result) })
        });
        revising.await
    }

    pub async fn share(&self, readers: &Readers) -> Result<(), StateFailure> {
        self.place.require_reader(readers)?;
        self.place.require_free_ancestors(None).await?;
        self.reseal(readers, true).await
    }

    pub async fn remove(&self) -> Result<(), StateFailure> {
        let object = self.object();
        let removing = object.revise(async |entry: Option<&Entry>| {
            let Some(Entry { arrival, contents }) = entry else { return Ok(Revision::Keep(())) };
            self.require_present(contents)?;
            if arrival.is_some() {
                self.place.require_free_ancestors(None).await?;
            }
            Ok::<_, StateFailure>(Revision::Replace(Contents::Reserved.into(), ()))
        });
        removing.await
    }

    pub fn changes(&self, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<T> { changes(self.clone(), interval) }

    // --- [CONTENTS]

    pub(crate) async fn reseal(&self, readers: &Readers, seals_plain: bool) -> Result<(), StateFailure> {
        let object = self.object();
        let resealing = object.revise(async |entry: Option<&Entry>| {
            let Some(Entry { arrival, contents }) = entry else { return Ok(Revision::Keep(())) };
            let contents = match contents {
                Contents::Reserved => Contents::Reserved,
                Contents::Moved { .. } => return Ok(Revision::Keep(())),
                Contents::Plain(value) if !seals_plain => Contents::Plain(value.clone()),
                Contents::Plain(value) => self.seal(value.clone(), Some(readers.clone()))?,
                Contents::Sealed { vault, value } => self.seal(self.unsealed(vault, value)?, Some(readers.clone()))?,
            };
            Ok::<_, StateFailure>(Revision::Replace(Entry { arrival: *arrival, contents }, ()))
        });
        resealing.await
    }

    async fn require_conditional_writes(&self) -> Result<(), StateFailure> {
        let object = self.object();
        let Some((stored, Entry { arrival, contents: Contents::Reserved })) = object.read().await? else { return Ok(()) };
        let reservation = || Object::encode(Entry { arrival, contents: Contents::Reserved });
        require_conditional_writes(&*self.place.store, object.path(), &stored.version, [reservation()?, reservation()?]).await
    }

    fn require_present(&self, contents: &Contents) -> Result<(), StateFailure> {
        match contents {
            Contents::Moved { to } => Err(StateFailure::Moved { partition: self.place.name(), to: to.clone() }),
            Contents::Reserved | Contents::Plain(_) | Contents::Sealed { .. } => Ok(()),
        }
    }

    pub(crate) fn object(&self) -> Object<Entry> { Object::new(&self.place.store, self.place.root.clone()) }

    pub(crate) fn seal(&self, value: serde_json::Value, readers: Option<Readers>) -> Result<Contents, StateFailure> {
        Ok(match Vault::create(readers)? {
            (Some(vault), seal) => Contents::Sealed { vault, value: seal.seal(&self.place.root, serde_json::to_vec(&value)?)?.into() },
            (None, _) => Contents::Plain(value),
        })
    }

    pub(crate) fn open(&self, contents: &Contents) -> Result<Option<serde_json::Value>, StateFailure> {
        self.require_present(contents)?;
        match contents {
            Contents::Reserved | Contents::Moved { .. } => Ok(None),
            Contents::Plain(value) => Ok(Some(value.clone())),
            Contents::Sealed { vault, value } => self.unsealed(vault, value).map(Some),
        }
    }

    fn unsealed(&self, vault: &Vault, value: &[u8]) -> Result<serde_json::Value, StateFailure> {
        let opened = Seal::of(Some(vault), self.place.key.as_deref())?.open(&self.place.root, value)?;
        decode(&*self.place.store, &self.place.root, &opened)
    }

    fn decode(&self, value: &serde_json::Value) -> Result<T, StateFailure> { serde_path_to_error::deserialize(value).map_err(|source| StateFailure::unread(&self.place, source)) }
}

impl<T: 'static> Versioned for Document<T> {
    type Version = Option<UpdateVersion>;

    fn place(&self) -> (&Arc<dyn Store>, &Path) { (&self.place.store, &self.place.root) }

    async fn version(&self, known: Option<&Self::Version>) -> Result<Self::Version, StateFailure> {
        let known = known.cloned().flatten();
        Ok(match self.place.store.read_since(&self.place.root, known.as_ref()).await? {
            Since::Unchanged => known,
            Since::Changed(current) => current.map(|stored| stored.version),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    #[must_use]
    pub fn document<T>(&self, name: &str) -> Document<T> { self.child(name).into_document() }

    pub(crate) const fn into_document<T>(self) -> Document<T> { Document { place: self, value: PhantomData } }
}
