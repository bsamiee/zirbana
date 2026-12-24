use core::error::Error;
use core::panic::AssertUnwindSafe;
use std::panic::resume_unwind;
use std::sync::Arc;

use futures::{FutureExt, TryStreamExt};
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use zirbana_accounts::Provider;

use super::variable;
use crate::runtime::stores::{keeps_archives, keeps_state};
use crate::support::unique;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn google_cloud_storage_keeps_state_and_archives() -> Result<(), Box<dyn Error>> {
    let bucket = GoogleCloudStorageBuilder::from_env().with_bucket_name(variable("GOOGLE_STATE_BUCKET")?).build()?;
    let (store, backend): (Arc<dyn ObjectStore>, String) = (Arc::new(bucket), unique("trial"));
    let attempted = AssertUnwindSafe(async {
        keeps_state(Arc::clone(&store), &backend).await?;
        keeps_archives(Arc::clone(&store), Provider::Google, &backend).await
    })
    .catch_unwind()
    .await;
    for found in store.list(Some(&Path::from(backend.as_str()))).try_collect::<Vec<_>>().await? {
        store.delete(&found.location).await?;
    }
    attempted.unwrap_or_else(|panic| resume_unwind(panic))
}
