use core::fmt;
use std::{collections::BTreeSet, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use jiff::Timestamp;
use object_store::{Result, UpdateVersion, path::Path};

use super::{Since, Store, Stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Replaceable(Mutex<Arc<dyn Store>>);

impl fmt::Display for Replaceable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", self.current()) }
}

impl Replaceable {
    pub const fn new(store: Arc<dyn Store>) -> Self { Self(Mutex::new(store)) }

    pub fn replace(&self, store: Arc<dyn Store>) { *self.0.lock() = store; }

    fn current(&self) -> Arc<dyn Store> { Arc::clone(&self.0.lock()) }
}

#[async_trait]
impl Store for Replaceable {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.current().read(key).await }

    async fn read_since(&self, key: &Path, known: Option<&UpdateVersion>) -> Result<Since> { self.current().read_since(key, known).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> { self.current().write(key, at, bytes).await }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.current().list(prefix).await }

    async fn folders(&self, prefix: &Path) -> Result<BTreeSet<Path>> { self.current().folders(prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.current().remove(key).await }

    async fn watch(&self, prefix: &Path) -> Result<BoxStream<'static, ()>> { self.current().watch(prefix).await }

    async fn time(&self, trial: &Path) -> Result<Timestamp> { self.current().time(trial).await }
}
