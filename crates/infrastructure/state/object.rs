use core::{marker::PhantomData, time::Duration};
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use object_store::{UpdateVersion, path::Path};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::sleep;
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::store::{Store, Stored};

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_PAUSE: Duration = Duration::from_secs(1);

const LOST_RACES: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(LONGEST_PAUSE).without_max_times().with_jitter();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Written<T> {
    id: Uuid,
    after: Option<Uuid>,
    value: T,
}

impl<T> Written<T> {
    pub(crate) fn new(value: T) -> Self { Self { id: Uuid::new_v4(), after: None, value } }
}

#[derive(Debug)]
pub(crate) enum Revision<T, R> {
    Keep(R),
    Replace(T, R),
    Continue(T),
    Outdated,
}

#[derive(Debug)]
pub(crate) struct Object<T> {
    store: Arc<dyn Store>,
    path: Path,
    value: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned> Object<T> {
    pub(crate) fn new(store: &Arc<dyn Store>, path: Path) -> Self { Self { store: Arc::clone(store), path, value: PhantomData } }

    pub(crate) const fn path(&self) -> &Path { &self.path }

    pub(crate) fn decode(&self, bytes: &[u8]) -> Result<T, StateFailure> { Ok(self.store.decode::<Written<T>>(&self.path, bytes)?.value) }

    pub(crate) async fn read(&self) -> Result<Option<(Stored, T)>, StateFailure> {
        let stored = self.store.read(&self.path).await?;
        stored.map(|stored| self.decode(&stored.bytes).map(|value| (stored, value))).transpose()
    }

    pub(crate) async fn write(&self, at: Option<&UpdateVersion>, written: &Written<&T>) -> Result<Option<UpdateVersion>, StateFailure> {
        Ok(self.store.write_confirmed(&self.path, at, &serde_json::to_vec(written)?.into()).await?)
    }

    pub(crate) async fn require_conditional_writes(&self) -> Result<(), StateFailure> {
        let Some((Stored { version, .. }, value)) = self.read().await? else { return Ok(()) };
        let recreated = match self.write(None, &Written::new(&value)).await? {
            Some(_) => self.write(None, &Written::new(&value)).await?,
            None => None,
        };
        self.write(Some(&version), &Written::new(&value)).await?;
        let stale = self.write(Some(&version), &Written::new(&value)).await?;
        recreated.or(stale).map_or(Ok(()), |_| Err(StateFailure::Unconditional { store: self.store.to_string() }))
    }

    pub(crate) async fn revise<R, E: From<StateFailure>>(&self, mut derive: impl AsyncFnMut(Option<(Timestamp, T)>) -> Result<Revision<T, R>, E>) -> Result<R, E> {
        let (mut pauses, mut attempted) = (LOST_RACES.build(), None::<(Uuid, R)>);
        loop {
            let stored = self.store.read(&self.path).await.map_err(StateFailure::from)?;
            let written = stored.as_ref().map(|stored| self.store.decode::<Written<T>>(&self.path, &stored.bytes)).transpose()?;
            let (last, former) = written.as_ref().map(|written| (written.id, written.after)).unzip();
            if let Some((_, result)) = attempted.take_if(|(attempt, _)| former == Some(Some(*attempt))) {
                break Ok(result);
            }
            let version = stored.as_ref().map(|stored| &stored.version);
            match derive(stored.as_ref().zip(written).map(|(stored, written)| (stored.modified, written.value))).await? {
                Revision::Keep(result) => break Ok(result),
                Revision::Replace(value, result) => {
                    let id = Uuid::new_v4();
                    if self.write(version, &Written { id, after: last, value: &value }).await?.is_some() {
                        break Ok(result);
                    }
                    attempted = Some((id, result));
                }
                Revision::Continue(value) => {
                    self.write(version, &Written { after: last, ..Written::new(&value) }).await?;
                    continue;
                }
                Revision::Outdated => (),
            }
            sleep(pauses.next().unwrap_or(LONGEST_PAUSE)).await;
        }
    }
}
