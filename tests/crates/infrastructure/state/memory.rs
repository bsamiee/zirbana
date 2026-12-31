use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::{SignedDuration, Timestamp};
use object_store::{Error, Result, UpdateVersion, memory::InMemory, path::Path};
use tokio::time::Instant;
use zirbana_faults::Failpoint;
use zirbana_state::{Holder, Partition, Store, store::Stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Change,
}

#[derive(Clone, derive_more::Debug, derive_more::Display)]
#[debug("memory")]
#[display("memory")]
pub struct Memory {
    objects: Arc<InMemory>,
    modified: Arc<Mutex<BTreeMap<Path, Timestamp>>>,
    started: Instant,
    point: Arc<Failpoint>,
    admits: Arc<dyn Fn(&Path, Access) -> Result<()> + Send + Sync>,
    ignores: fn(Option<&UpdateVersion>) -> bool,
}

impl Default for Memory {
    fn default() -> Self { Self { objects: Arc::default(), modified: Arc::default(), started: Instant::now(), point: Failpoint::off(), admits: Arc::new(|_, _| Ok(())), ignores: |_| false } }
}

impl Memory {
    pub fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self.clone() } }

    pub fn admitting(self, admits: impl Fn(&Path, Access) -> Result<()> + Send + Sync + 'static) -> Self { Self { admits: Arc::new(admits), ..self } }

    pub fn ignoring(self, ignores: fn(Option<&UpdateVersion>) -> bool) -> Self { Self { ignores, ..self } }

    pub async fn copied(&self) -> Result<Self> {
        let copy = Self::default();
        for key in self.list(&Path::default()).await? {
            copy.write(&key, None, self.read(&key).await?.map_or_default(|found| found.bytes)).await?;
        }
        Ok(copy)
    }

    async fn answer<T>(&self, key: &Path, access: Access, effect: impl Future<Output = Result<T>>) -> Result<T> {
        (self.admits)(key, access)?;
        self.point.call(effect, || Error::Generic { store: "memory", source: "the reply was lost".into() }).await
    }

    fn now(&self) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::try_from(self.started.elapsed()).unwrap_or(SignedDuration::MAX) }
}

#[async_trait]
impl Store for Memory {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        let stored = self.answer(key, Access::Read, Store::read(&self.objects, key)).await?;
        Ok(stored.map(|entry| Stored { modified: self.modified.lock().get(key).copied().unwrap_or(entry.modified), ..entry }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let writing = async {
            let current = Store::read(&self.objects, key).await?.map(|stored| stored.version);
            let written = Store::write(&self.objects, key, if (self.ignores)(at) { current.as_ref() } else { at }, bytes).await?;
            self.modified.lock().extend(written.iter().map(|_| (key.clone(), self.now())));
            Ok(written)
        };
        self.answer(key, Access::Change, writing).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.answer(prefix, Access::Read, Store::list(&self.objects, prefix)).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.answer(key, Access::Change, Store::remove(&self.objects, key)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn holder(user: impl Into<String>) -> Holder {
    Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH }
}

pub fn over(store: impl Store + 'static) -> Partition { Partition { store: Arc::new(store), root: Path::from("shop/production"), .. } }
