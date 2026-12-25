use core::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use tokio::sync::OnceCell;

use crate::errors::ProviderError;

// --- [TYPES] ---------------------------------------------------------------------------

type Slot = Arc<dyn Any + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub(crate) struct Cache(Arc<Mutex<BTreeMap<(TypeId, String), Slot>>>);

impl Cache {
    pub(crate) async fn get<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        let slot = Arc::clone(self.0.lock().entry((TypeId::of::<T>(), key.to_owned())).or_insert_with(|| Arc::<OnceCell<T>>::default()));
        slot.downcast::<OnceCell<T>>().unwrap_or_default().get_or_try_init(|| load()).await.cloned()
    }
}
