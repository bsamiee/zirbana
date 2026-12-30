use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::{SignedDuration, Timestamp};
use object_store::{Error, Result, UpdateVersion, memory::InMemory, path::Path};
use tokio::time::Instant;
use zirbana_faults::Failpoint;
use zirbana_state::{Holder, Partition, Store, store::Stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("memory")]
pub struct Memory {
    objects: Arc<InMemory>,
    modified: Arc<Mutex<BTreeMap<Path, Timestamp>>>,
    started: Instant,
    point: Arc<Failpoint>,
}

impl Default for Memory {
    fn default() -> Self { Self { objects: Arc::default(), modified: Arc::default(), started: Instant::now(), point: Failpoint::off() } }
}

impl Memory {
    #[must_use]
    pub fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self.clone() } }

    pub async fn copied(&self) -> Result<Self> {
        let copy = Self::default();
        for key in self.list(&Path::default()).await? {
            copy.write(&key, None, self.read(&key).await?.map_or_default(|found| found.bytes)).await?;
        }
        Ok(copy)
    }

    fn now(&self) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::try_from(self.started.elapsed()).unwrap_or(SignedDuration::MAX) }
}

#[async_trait]
impl Store for Memory {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        let stored = self.point.call(Store::read(&self.objects, key), lost).await?;
        Ok(stored.map(|entry| Stored { modified: self.modified.lock().get(key).copied().unwrap_or(entry.modified), ..entry }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let writing = async {
            let written = Store::write(&self.objects, key, at, bytes).await?;
            self.modified.lock().extend(written.iter().map(|_| (key.clone(), self.now())));
            Ok(written)
        };
        self.point.call(writing, lost).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.point.call(Store::list(&self.objects, prefix), lost).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.point.call(Store::remove(&self.objects, key), lost).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn holder(user: impl Into<String>) -> Holder {
    Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH }
}

pub fn over(store: impl Store + 'static) -> Partition { Partition { store: Arc::new(store), root: Path::from("shop/production"), .. } }

fn lost() -> Error { Error::Generic { store: "memory", source: "the reply was lost".into() } }
