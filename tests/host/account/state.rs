use core::error::Error;
use core::panic::AssertUnwindSafe;
use std::env;
use std::panic::resume_unwind;
use std::sync::Arc;

use futures::{FutureExt, TryStreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use zirbana_accounts::Provider;

use super::variable;
use crate::runtime::stores::{keeps_archives, keeps_state};
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn emptied<T>(store: &Arc<dyn ObjectStore>, backend: &str, attempt: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<T, Box<dyn Error>> {
    let attempted = AssertUnwindSafe(attempt).catch_unwind().await;
    for found in store.list(Some(&Path::from(backend))).try_collect::<Vec<_>>().await? {
        store.delete(&found.location).await?;
    }
    attempted.unwrap_or_else(|panic| resume_unwind(panic))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn google_cloud_storage_keeps_state_and_archives() -> Result<(), Box<dyn Error>> {
    let store: Arc<dyn ObjectStore> = Arc::new(GoogleCloudStorageBuilder::from_env().with_bucket_name(variable("GOOGLE_STATE_BUCKET")?).build()?);
    let backend = unique("trial");
    let attempt = async {
        keeps_state(Arc::clone(&store), &backend).await?;
        keeps_archives(Arc::clone(&store), Provider::Google, &backend).await
    };
    emptied(&store, &backend, attempt).await
}

#[tokio::test]
async fn cloudflare_r2_keeps_state() -> Result<(), Box<dyn Error>> {
    let builder = AmazonS3Builder::new().with_endpoint(variable("R2_ENDPOINT")?).with_region("auto").with_bucket_name(variable("R2_STATE_BUCKET")?);
    let builder = builder.with_access_key_id(variable("R2_ACCESS_KEY_ID")?).with_secret_access_key(variable("R2_SECRET_ACCESS_KEY")?);
    let store: Arc<dyn ObjectStore> = Arc::new(env::var("R2_SESSION_TOKEN").into_iter().fold(builder, AmazonS3Builder::with_token).build()?);
    let backend = unique("trial");
    emptied(&store, &backend, keeps_state(Arc::clone(&store), &backend)).await
}
