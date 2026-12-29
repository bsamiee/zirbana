use core::fmt;
use std::{fs::File, sync::Arc};

use async_trait::async_trait;
use azure_core::{
    credentials::TokenCredential,
    http::{Body, Url},
};
use azure_storage_blob::{
    BlobContainerClient, BlobServiceClient,
    models::{BlobClientDeleteOptions, BlobClientGetPropertiesOptions, BlobClientGetPropertiesResultHeaders, BlobClientUploadOptions, BlobContainerClientListBlobsOptions, ListBlobsIncludeItem},
    stream::tokio::FileStream,
};
use futures::TryStreamExt;
use jiff::Timestamp;
use object_store::ObjectStore;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

use super::objects::{DELETE, Objects, UPLOAD};
use super::{Backend, Hold, Object, Store, Upload, created};

// --- [TYPES] ---------------------------------------------------------------------------

struct Azure {
    objects: Objects,
    container: BlobContainerClient,
}

impl fmt::Debug for Azure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(&self.objects, formatter) }
}

impl Store {
    pub fn azure(client: Arc<dyn ObjectStore>, endpoint: &str, container: &str, credential: Arc<dyn TokenCredential>) -> Result<Self, ProviderError> {
        let provider = Provider::Azure;
        let endpoint = Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the archive container"))?;
        let service = BlobServiceClient::new(endpoint, Some(credential), None).map_err(ProviderError::sdk(provider, "open the archive container"))?;
        Ok(Self(Arc::new(Azure { objects: Objects { client, provider, .. }, container: service.blob_container_client(container) })))
    }
}

#[async_trait]
impl Backend for Azure {
    fn provider(&self) -> Provider { self.objects.provider }

    fn metadata_limit(&self) -> usize { 8192 }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> { self.objects.list(prefix).await }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> {
        let options = BlobContainerClientListBlobsOptions { prefix: Some(prefix.to_owned()), include: Some(vec![ListBlobsIncludeItem::Versions]), ..Default::default() };
        let failed = ProviderError::sdk(self.provider(), "list the archive versions");
        self.container
            .list_blobs(Some(options))
            .map_err(&failed)?
            .map_err(failed)
            .and_then(async |blob| Ok((blob.name.ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))?, blob.version_id)))
            .try_collect()
            .await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let options = BlobClientGetPropertiesOptions { version_id: version.map(str::to_owned), ..Default::default() };
        let failed = ProviderError::sdk(self.provider(), "read the archive's metadata");
        let answer = self.container.blob_client(self.objects.path(key)?.as_ref()).get_properties(Some(options)).await;
        present(answer.map_err(&failed))?
            .map(|headers| {
                let hold = match headers.legal_hold().map_err(&failed)? {
                    Some(true) => Some(Hold::Indefinite),
                    _ => headers.immutability_policy_expires_on().map_err(&failed)?.map(|date| Timestamp::from_nanosecond(date.unix_timestamp_nanos()).map_or(Hold::Indefinite, Hold::Until)),
                };
                Ok(Object {
                    version: headers.version_id().map_err(&failed)?,
                    bytes: headers.content_length().map_err(&failed)?.ok_or_else(|| ProviderError::incomplete(self.provider(), key))?,
                    metadata: headers.metadata().map_err(failed)?,
                    hold,
                })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        self.require_unlocked(key, retain_until)?;
        let blob = self.container.blob_client(self.objects.path(key)?.as_ref());
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider(), UPLOAD))?;
        let body = FileStream::builder(file.into_parts().0).build().await.map_err(ProviderError::sdk(self.provider(), UPLOAD))?;
        let metadata = metadata.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect();
        let options = BlobClientUploadOptions { blob_content_type: Some(content_type.to_owned()), metadata: Some(metadata), ..Default::default() };
        let answer = blob.upload(Body::from(body).into(), Some(options.if_not_exists())).await;
        created(answer.map(|stored| Uploaded::Stored { version: stored.version_id }).map_err(|source| ProviderError::sdk(self.provider(), UPLOAD)(source).mutation()))
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> { self.objects.download(key, version, file).await }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        match version {
            None => self.objects.remove(key, None).await,
            Some("") => Err(self.provider().refuse(key, Refusal::Invalid("its version is empty"))),
            Some(version) => {
                let options = BlobClientDeleteOptions { version_id: Some(version.to_owned()), ..Default::default() };
                let answer = self.container.blob_client(self.objects.path(key)?.as_ref()).delete(Some(options)).await;
                present(answer.map(drop).map_err(|source| ProviderError::sdk(self.provider(), DELETE)(source).mutation())).map(drop)
            }
        }
    }
}
