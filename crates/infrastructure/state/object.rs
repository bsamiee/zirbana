use core::{marker::PhantomData, time::Duration};
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use bytes::Bytes;
use object_store::{UpdateVersion, path::Path};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::sleep;
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::store::{Store, Stored, decode, write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_PAUSE: Duration = Duration::from_secs(1);

const LOST_RACES: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(LONGEST_PAUSE).without_max_times().with_jitter();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Written<T> {
    id: Uuid,
    after: Option<Uuid>,
    value: T,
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

    pub(crate) fn encode(value: T) -> Result<Bytes, StateFailure> { Ok(serde_json::to_vec(&Written { id: Uuid::new_v4(), after: None, value })?.into()) }

    pub(crate) fn decode(&self, bytes: &[u8]) -> Result<T, StateFailure> { self.written(bytes).map(|written| written.value) }

    fn written(&self, bytes: &[u8]) -> Result<Written<T>, StateFailure> { decode(&*self.store, &self.path, bytes) }

    pub(crate) async fn require_conditional_writes(&self) -> Result<(), StateFailure> {
        let Some(Stored { version, bytes, .. }) = self.store.read(&self.path).await? else { return Ok(()) };
        let [first, second] = [Self::encode(self.decode(&bytes)?)?, Self::encode(self.decode(&bytes)?)?];
        let store = &*self.store;
        let recreated = match write_confirmed(store, &self.path, None, &first).await? {
            Some(_) => write_confirmed(store, &self.path, None, &second).await?,
            None => None,
        };
        write_confirmed(store, &self.path, Some(&version), &first).await?;
        let stale = write_confirmed(store, &self.path, Some(&version), &second).await?;
        recreated.or(stale).map_or(Ok(()), |_| Err(StateFailure::Unconditional { store: store.to_string() }))
    }

    pub(crate) async fn read(&self) -> Result<Option<(Stored, T)>, StateFailure> {
        let stored = self.store.read(&self.path).await?;
        stored.map(|stored| self.decode(&stored.bytes).map(|value| (stored, value))).transpose()
    }

    pub(crate) async fn revise<R, E: From<StateFailure>>(&self, mut derive: impl AsyncFnMut(Option<&T>) -> Result<Revision<T, R>, E>) -> Result<R, E> {
        let (mut pauses, mut attempted) = (LOST_RACES.build(), None::<(Uuid, R)>);
        loop {
            let stored = self.store.read(&self.path).await.map_err(StateFailure::from)?;
            let written = stored.as_ref().map(|stored| self.written(&stored.bytes)).transpose()?;
            let (version, after) = (stored.as_ref().map(|stored| &stored.version), written.as_ref().map(|written| written.id));
            let former = written.as_ref().and_then(|written| written.after);
            if let Some((_, result)) = attempted.take_if(|(attempt, _)| former == Some(*attempt)) {
                break Ok(result);
            }
            match derive(written.as_ref().map(|written| &written.value)).await? {
                Revision::Keep(result) => break Ok(result),
                Revision::Replace(value, result) => {
                    let id = Uuid::new_v4();
                    if self.replace(version, &Written { id, after, value }).await? {
                        break Ok(result);
                    }
                    attempted = Some((id, result));
                }
                Revision::Continue(value) => {
                    self.replace(version, &Written { id: Uuid::new_v4(), after, value }).await?;
                    continue;
                }
                Revision::Outdated => (),
            }
            sleep(pauses.next().unwrap_or(LONGEST_PAUSE)).await;
        }
    }

    async fn replace(&self, version: Option<&UpdateVersion>, written: &Written<T>) -> Result<bool, StateFailure> {
        let bytes = Bytes::from(serde_json::to_vec(written)?);
        Ok(write_confirmed(&*self.store, &self.path, version, &bytes).await?.is_some())
    }
}
