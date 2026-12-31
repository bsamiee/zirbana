use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::{SignedDuration, Timestamp};
use object_store::{Error, Result, UpdateVersion, path::Path};
use tokio::time::Instant;
use uuid::Uuid;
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
    records: Arc<Mutex<BTreeMap<Path, Stored>>>,
    started: Instant,
    point: Arc<Failpoint>,
    admits: Arc<dyn Fn(&Path, Access) -> Result<()> + Send + Sync>,
    ignores: fn(Option<&UpdateVersion>) -> bool,
}

impl Default for Memory {
    fn default() -> Self { Self { records: Arc::default(), started: Instant::now(), point: Failpoint::off(), admits: Arc::new(|_, _| Ok(())), ignores: |_| false } }
}

impl Memory {
    pub fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self.clone() } }

    pub fn admitting(self, admits: impl Fn(&Path, Access) -> Result<()> + Send + Sync + 'static) -> Self { Self { admits: Arc::new(admits), ..self } }

    pub fn ignoring(self, ignores: fn(Option<&UpdateVersion>) -> bool) -> Self { Self { ignores, ..self } }

    pub fn copied(&self) -> Self { Self { records: Arc::new(Mutex::new(self.records.lock().clone())), ..self.clone() } }

    async fn answer<T>(&self, key: &Path, access: Access, effect: impl FnOnce(&mut BTreeMap<Path, Stored>) -> T) -> Result<T> {
        (self.admits)(key, access)?;
        self.point.call(async { Ok(effect(&mut self.records.lock())) }, || Error::Generic { store: "memory", source: "the reply was lost".into() }).await
    }

    fn now(&self) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::try_from(self.started.elapsed()).unwrap_or(SignedDuration::MAX) }
}

#[async_trait]
impl Store for Memory {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.answer(key, Access::Read, |records| records.get(key).cloned()).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let writing = |records: &mut BTreeMap<Path, Stored>| {
            let is_current = (self.ignores)(at) || records.get(key).map(|stored| &stored.version) == at;
            is_current.then(|| {
                let version = UpdateVersion { e_tag: Some(Uuid::new_v4().to_string()), version: None };
                records.insert(key.clone(), Stored { version: version.clone(), modified: self.now(), bytes });
                version
            })
        };
        self.answer(key, Access::Change, writing).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        let is_below = |key: &&Path| key.prefix_match(prefix).is_some_and(|mut names| names.next().is_some());
        self.answer(prefix, Access::Read, |records| records.keys().filter(is_below).cloned().collect()).await
    }

    async fn remove(&self, key: &Path) -> Result<()> { self.answer(key, Access::Change, |records| drop(records.remove(key))).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn holder(user: impl Into<String>) -> Holder {
    Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH }
}

pub fn over(store: impl Store + 'static) -> Partition { Partition { store: Arc::new(store), root: Path::from("shop/production"), .. } }
