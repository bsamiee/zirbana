use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use age::x25519::Identity;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use tokio::task;
use zirbana_document::{Kind, Name};
use zirbana_plan::StateUnit;

use crate::file::{FileLock, received};
use crate::{Holder, Lock, ObjectKind, Record, Revision, StateError, StateLocation, Store, decoded, files};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub request: String,
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<NonZero<u64>>,
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnvironmentState {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub servers: BTreeMap<Name, Allocation>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, DisplayFromStr>")]
    pub volumes: BTreeMap<Name, Name>,
    pub record: Record,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum EnvironmentStore<'store> {
    File { store: &'store Path, backend: &'store Name },
    Bucket { store: &'store Store, root: &'store Identity },
}

#[must_use]
pub struct EnvironmentLock<'store> {
    held: Held<'store>,
    saved: Option<Vec<u8>>,
}

enum Held<'store> {
    File(FileLock),
    Bucket { lock: Box<Lock<'store>>, root: &'store Identity },
}

impl fmt::Debug for EnvironmentStore<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { store, backend } => f.debug_struct("File").field("store", store).field("backend", backend).finish(),
            Self::Bucket { store, root: _ } => f.debug_struct("Bucket").field("store", store).finish_non_exhaustive(),
        }
    }
}

impl fmt::Debug for EnvironmentLock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct(stringify!(EnvironmentLock)).finish_non_exhaustive() }
}

impl<'store> EnvironmentStore<'store> {
    pub async fn read(&self, environment: &Name) -> Result<EnvironmentState, StateError> {
        match *self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                task::spawn_blocking(move || decoded(StateLocation::File(file.clone()), received(&file)?.as_deref())).await.map_err(io::Error::from)?
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                decoded(store.location(&unit), store.open(&unit, ObjectKind::State, root).await?.as_deref())
            }
        }
    }

    pub async fn open(&self, environment: &Name, holder: &Holder) -> Result<(EnvironmentState, EnvironmentLock<'store>), StateError> {
        match *self {
            Self::File { store, backend } => {
                let (lock, saved, state) = FileLock::load(paths(store, backend, environment)).await?;
                Ok((state, EnvironmentLock { held: Held::File(lock), saved }))
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                let at = store.location(&unit);
                let mut lock = store.lock(unit, holder).await?;
                let opened = async {
                    lock.resume().await?;
                    let saved = lock.state(root)?;
                    Ok((decoded(at, saved.as_deref())?, saved))
                }
                .await;
                match opened {
                    Ok((state, saved)) => Ok((state, EnvironmentLock { held: Held::Bucket { lock: Box::new(lock), root }, saved })),
                    Err(source) => match lock.release().await {
                        Ok(()) => Err(source),
                        Err(release) => Err(StateError::Unreleased { source: Box::new(source), release: Box::new(release) }),
                    },
                }
            }
        }
    }
}

impl EnvironmentLock<'_> {
    pub async fn save(&mut self, state: &EnvironmentState) -> Result<(), StateError> { self.persist(state, None).await }

    pub async fn applied(&mut self, state: &mut EnvironmentState, identity: DeploymentIdentity) -> Result<(), StateError> {
        let pending = state.pending.take();
        let changed = state.applied.as_ref().is_none_or(|prior| prior.fingerprint != identity.fingerprint);
        let history = changed.then_some(identity.revision);
        let previous = changed.then(|| state.applied.replace(identity));
        self.persist(state, history).await.inspect_err(|_| {
            state.pending = pending;
            if let Some(prior) = previous {
                state.applied = prior;
            }
        })
    }

    pub async fn release(self) -> Result<(), StateError> {
        match self.held {
            Held::File(_) => Ok(()),
            Held::Bucket { mut lock, root: _ } => lock.release().await,
        }
    }

    async fn persist(&mut self, state: &EnvironmentState, history: Option<Revision>) -> Result<(), StateError> {
        let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::from)?;
        if history.is_none() && self.saved.as_ref() == Some(&bytes) {
            return Ok(());
        }
        self.saved = Some(match &mut self.held {
            Held::File(held) => {
                let held = held.clone();
                task::spawn_blocking(move || held.replace(&bytes).map(|()| bytes)).await.map_err(io::Error::from)??
            }
            Held::Bucket { lock, root } => {
                let objects = iter::once(ObjectKind::State).chain(history.map(ObjectKind::History)).map(|kind| (kind, bytes.as_slice()));
                lock.save(root, objects).await?;
                bytes
            }
        });
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn paths(store: &Path, backend: &Name, environment: &Name) -> [PathBuf; 2] { files(&store.join(backend.to_string()).join(Kind::Environment.to_string()), environment) }
