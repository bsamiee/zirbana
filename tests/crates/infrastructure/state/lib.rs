#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::{SignedDuration, Timestamp};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{Error, Result, UpdateVersion};
use tokio::time::Instant;
use zirbana_faults::Line;
use zirbana_state::store::Stored;
use zirbana_state::{Environment, Holder, Store};

// --- [MODULES] -------------------------------------------------------------------------

mod model;

pub use model::{Parted, Step, follows, keeps};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("memory")]
pub struct Memory {
    objects: Arc<InMemory>,
    written: Arc<Mutex<BTreeMap<Path, Timestamp>>>,
    started: Instant,
    line: Arc<Line>,
}

impl Default for Memory {
    fn default() -> Self { Self { objects: Arc::default(), written: Arc::default(), started: Instant::now(), line: Arc::new(Line::intact()) } }
}

impl Memory {
    #[must_use]
    pub fn behind(&self, line: &Arc<Line>) -> Self { Self { line: Arc::clone(line), ..self.clone() } }

    pub async fn copied(&self) -> Result<Self> {
        let copy = Self::default();
        for key in Store::list(self, &Path::default()).await? {
            copy.write(&key, None, self.read(&key).await?.map_or_default(|found| found.bytes)).await?;
        }
        Ok(copy)
    }

    fn now(&self) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::try_from(self.started.elapsed()).unwrap_or(SignedDuration::MAX) }
}

#[async_trait]
impl Store for Memory {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        let found = self.line.call(Store::read(&self.objects, key), lost).await?;
        let modified = self.written.lock().unwrap_or_else(PoisonError::into_inner).get(key).copied();
        Ok(found.map(|found| Stored { modified: modified.unwrap_or(found.modified), ..found }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let writing = async {
            let written = Store::write(&self.objects, key, at, bytes).await?;
            self.written.lock().unwrap_or_else(PoisonError::into_inner).extend(written.iter().map(|_| (key.clone(), self.now())));
            Ok(written)
        };
        self.line.call(writing, lost).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.line.call(Store::list(&self.objects, prefix), lost).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.line.call(Store::remove(&self.objects, key), lost).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn holder(user: impl Into<String>) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

pub fn over(store: impl Store + 'static) -> Environment { Environment { store: Arc::new(store), root: Path::from("shop/production"), .. } }

fn lost() -> Error { Error::Generic { store: "memory", source: "the reply was lost".into() } }
