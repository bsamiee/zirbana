use core::{fmt, num::NonZero};
use std::{fs::File, sync::Arc};

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_storage::client::{Storage, StorageControl};
use jiff::Timestamp;
use object_store::ObjectStore;
use zirbana_accounts::google::{Client, items, optional, write_error};
use zirbana_accounts::{Provider, ProviderError, present};
use zirbana_object_storage::transfers::Uploaded;

use super::objects::{DELETE, Objects, UPLOAD};
use super::{Backend, Hold, Object, Store, Upload, created};

// --- [TYPES] ---------------------------------------------------------------------------

struct Google {
    objects: Objects,
    account: Client,
    bucket: String,
}

impl fmt::Debug for Google {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(&self.objects, formatter) }
}

impl Store {
    #[must_use]
    pub fn google(client: Arc<dyn ObjectStore>, bucket: &str, account: Client) -> Self {
        Self(Arc::new(Google { objects: Objects { client, provider: Provider::Google, .. }, account, bucket: format!("projects/_/buckets/{bucket}") }))
    }
}

#[async_trait]
impl Backend for Google {
    fn provider(&self) -> Provider { self.objects.provider }

    fn metadata_limit(&self) -> usize { 8192 }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> { self.objects.list(prefix).await }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> {
        let objects = self.account.open(StorageControl::builder()).await?.list_objects().set_parent(&self.bucket).set_prefix(prefix).set_versions(true);
        items(objects.by_item()).map_ok(|object| (object.name, Some(object.generation.to_string()))).map_err(ProviderError::sdk(self.provider(), "list the archive generations")).try_collect().await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        const READ: &str = "read the archive's metadata";
        let request = self.account.open(StorageControl::builder()).await?.get_object().set_bucket(&self.bucket).set_object(self.objects.path(key)?.as_ref());
        optional(request.set_generation(version.map(generation).transpose()?.unwrap_or_default()).send().await, READ)?
            .map(|object| {
                let retention = object.retention.and_then(|retention| retention.retain_until_time);
                let until = object.retention_expire_time.into_iter().chain(retention).map(|date| Timestamp::new(date.seconds(), date.nanos()).map_or(Hold::Indefinite, Hold::Until));
                let is_held = object.temporary_hold || object.event_based_hold == Some(true);
                Ok(Object {
                    version: Some(object.generation.to_string()),
                    bytes: u64::try_from(object.size).map_err(ProviderError::sdk(self.provider(), READ))?,
                    metadata: object.metadata,
                    hold: is_held.then_some(Hold::Indefinite).or_else(|| until.max()),
                })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        self.require_unlocked(key, retain_until)?;
        let path = self.objects.path(key)?;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider(), UPLOAD))?;
        let open = async || Storage::builder().with_credentials(self.account.credentials()).build().await.map_err(ProviderError::sdk(self.provider(), "open Google Cloud Storage"));
        let storage = self.account.cache.get("", open).await?;
        let metadata = metadata.iter().map(|(name, value)| ((*name).to_owned(), value.clone()));
        let upload = storage.write_object(&self.bucket, path.as_ref(), file.into_parts().0).set_if_generation_match(0).set_content_type(content_type).set_metadata(metadata);
        created(Box::pin(upload.send_unbuffered()).await.map(|stored| Uploaded::Stored { version: Some(stored.generation.to_string()) }).map_err(write_error(UPLOAD)))
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> { self.objects.download(key, version, file).await }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let Some(version) = version else { return self.objects.remove(key, None).await };
        let request = self.account.open(StorageControl::builder()).await?.delete_object().set_bucket(&self.bucket).set_object(self.objects.path(key)?.as_ref());
        present(request.set_generation(generation(version)?).send().await.map_err(write_error(DELETE))).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn generation(version: &str) -> Result<i64, ProviderError> { version.parse::<NonZero<i64>>().map(NonZero::get).map_err(ProviderError::sdk(Provider::Google, "address the archive generation")) }
