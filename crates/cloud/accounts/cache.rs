use core::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::OnceCell;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

type Slot = Arc<OnceCell<Box<dyn Any + Send + Sync>>>;

#[derive(Debug, Clone, Default)]
pub(crate) struct Cache(Arc<Mutex<BTreeMap<(TypeId, String), Slot>>>);

impl Cache {
    pub(crate) async fn get<T>(&self, provider: Provider, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        let slot = Arc::clone(self.0.lock().unwrap_or_else(PoisonError::into_inner).entry((TypeId::of::<T>(), key.to_owned())).or_default());
        let held = slot.get_or_try_init(async || load().await.map(|value| Box::new(value) as Box<dyn Any + Send + Sync>)).await?;
        held.downcast_ref::<T>().cloned().ok_or_else(|| ProviderError::sdk(provider, "read a held value")("it has another type"))
    }
}
