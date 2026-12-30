use core::{fmt, num::NonZero};
use std::{fs::File, sync::Arc};

use async_trait::async_trait;
use azure_core::{
    credentials::TokenCredential,
    error::{Error, ErrorKind},
    http::{Body, NoFormat, Response, StatusCode, Url},
    time::OffsetDateTime,
};
use azure_storage_blob::{
    BlobContainerClient, BlobServiceClient,
    models::{
        BlobClientDeleteOptions, BlobClientDownloadOptions, BlobClientGetPropertiesOptions, BlobClientGetPropertiesResult, BlobClientGetPropertiesResultHeaders,
        BlobClientSetImmutabilityPolicyOptions, BlobClientUploadOptions, BlobContainerClientGetPropertiesResultHeaders, BlobContainerClientListBlobsOptions, DeleteSnapshotsOptionType,
        ImmutabilityPolicyMode, ListBlobsIncludeItem, StorageErrorCode,
    },
    stream::tokio::FileStream,
};
use futures::TryStreamExt;
use jiff::Timestamp;
use tokio_util::task::TaskTracker;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use super::{Backend, CONCURRENT_PARTS, Creation, DELETE, DOWNLOAD, Hold, LIST, Object, ObjectLock, ObjectVersion, READ, Removal, Store, UPLOAD, Upload, Versions, part_bytes, write_to};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;
const CURRENT_VERSION: &str = "OperationNotAllowedOnRootBlob";
const DELETE_UNAUTHORIZED: &str = "delete the archive. In a container that keeps versions its login needs the action `blobs/deleteBlobVersion/action`, which the role `Storage Blob Data Owner` has";
const LOCK: &str = "lock the archive";

// --- [TYPES] ---------------------------------------------------------------------------

struct Azure {
    container: BlobContainerClient,
}

impl fmt::Debug for Azure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Azure").field("container", &self.container.url().as_str()).finish() }
}

impl Store {
    pub fn azure(endpoint: &str, container: &str, credential: Arc<dyn TokenCredential>) -> Result<Self, ProviderError> {
        let endpoint = Url::parse(endpoint).map_err(ProviderError::sdk(PROVIDER, "address the archive container"))?;
        let service = BlobServiceClient::new(endpoint, Some(credential), None).map_err(ProviderError::sdk(PROVIDER, "open the archive container"))?;
        Ok(Self::new(Azure { container: service.blob_container_client(container) }))
    }
}

impl Azure {
    async fn properties(&self, key: &str, version: Option<&str>) -> Result<Option<Response<BlobClientGetPropertiesResult, NoFormat>>, ProviderError> {
        let options = BlobClientGetPropertiesOptions { version_id: version.map(str::to_owned), ..Default::default() };
        present(self.container.blob_client(key).get_properties(Some(options)).await.map_err(ProviderError::sdk(PROVIDER, READ)))
    }

    async fn delete(&self, key: &str, options: BlobClientDeleteOptions<'_>) -> Result<(), Error> { self.container.blob_client(key).delete(Some(options)).await.map(drop) }

    async fn delete_version(&self, key: &str, version: &str) -> Result<(), Error> { self.delete(key, BlobClientDeleteOptions { version_id: Some(version.to_owned()), ..Default::default() }).await }

    async fn demote(&self, key: &str, version: &str) -> Result<(), ProviderError> {
        let Some(headers) = self.properties(key, Some(version)).await? else { return Ok(()) };
        let is_held = hold(&headers)?.is_some_and(|hold| hold.is_active(Timestamp::now()));
        (!is_held).ok_or_else(|| PROVIDER.refuse(key, Refusal::State("a retention policy or legal hold keeps it")))?;
        let if_match = headers.etag().map_err(ProviderError::sdk(PROVIDER, READ))?.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        let demoting = self.delete(key, BlobClientDeleteOptions { if_match: Some(if_match), delete_snapshots: Some(DeleteSnapshotsOptionType::Include), ..Default::default() });
        match demoting.await {
            Err(replaced) if replaced.http_status() == Some(StatusCode::PreconditionFailed) => Ok(()),
            answer => deleted(answer),
        }
    }
}

#[async_trait]
impl Backend for Azure {
    fn provider(&self) -> Provider { PROVIDER }

    fn object_lock(&self) -> Option<&dyn ObjectLock> { Some(self) }

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        let include = (versions == Versions::All).then(|| vec![ListBlobsIncludeItem::Versions]);
        let options = BlobContainerClientListBlobsOptions { prefix: Some(prefix.to_owned()), include, ..Default::default() };
        let failed = ProviderError::sdk(PROVIDER, LIST);
        self.container
            .list_blobs(Some(options))
            .map_err(&failed)?
            .map_err(failed)
            .and_then(async |blob| {
                let received = blob.properties.and_then(|properties| timestamp(properties.creation_time?).ok());
                let version = blob.version_id;
                blob.name.zip(received).map(|(key, received)| ObjectVersion { key, version, received }).ok_or_else(|| ProviderError::incomplete(PROVIDER, prefix))
            })
            .try_collect()
            .await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let failed = ProviderError::sdk(PROVIDER, READ);
        self.properties(key, version)
            .await?
            .map(|headers| {
                Ok(Object {
                    version: headers.version_id().map_err(&failed)?,
                    bytes: headers.content_length().map_err(&failed)?.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?,
                    metadata: headers.metadata().map_err(failed)?,
                    hold: hold(&headers)?,
                })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>, _: &TaskTracker) -> Result<Creation, ProviderError> {
        const BLOCK_BYTES: NonZero<u64> = NonZero::new(4 << 20).unwrap();
        const MAX_BLOCKS: NonZero<u64> = NonZero::new(50_000).unwrap();
        const MAX_METADATA_BYTES: usize = 8 << 10;
        let metadata_bytes = metadata.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>();
        (metadata_bytes <= MAX_METADATA_BYTES).ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its description does not fit into the 8 KiB of metadata of a blob")))?;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?;
        let bytes = file.metadata().await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?.len();
        let body = FileStream::builder(file.into_parts().0).build().await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?;
        let options = BlobClientUploadOptions {
            blob_content_type: Some(content_type.to_owned()),
            metadata: Some(metadata),
            immutability_policy_expiry: retain_until.map(date).transpose()?,
            immutability_policy_mode: retain_until.map(|_| ImmutabilityPolicyMode::Locked),
            parallel: Some(CONCURRENT_PARTS),
            partition_size: Some(part_bytes(bytes, BLOCK_BYTES, MAX_BLOCKS)),
            ..Default::default()
        };
        let answer = self.container.blob_client(key).upload(Body::from(body).into(), Some(options.if_not_exists())).await;
        let stored = answer.map_err(|source| ProviderError::sdk(PROVIDER, UPLOAD)(source).mutation())?;
        Ok(Creation::Stored { version: stored.version_id })
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        let options = BlobClientDownloadOptions { version_id: version.map(str::to_owned), parallel: Some(CONCURRENT_PARTS), ..Default::default() };
        let answer = self.container.blob_client(key).download(Some(options)).await;
        let Some(blob) = present(answer.map_err(ProviderError::sdk(PROVIDER, DOWNLOAD)))? else { return Ok(false) };
        write_to(file, blob.body.map_err(ProviderError::sdk(PROVIDER, DOWNLOAD)), PROVIDER).await.map(|()| true)
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError> {
        let answer = match version {
            None => deleted(self.delete(key, BlobClientDeleteOptions { delete_snapshots: Some(DeleteSnapshotsOptionType::Include), ..Default::default() }).await),
            Some("") => Err(PROVIDER.refuse(key, Refusal::Invalid("its version is empty"))),
            Some(version) => match self.delete_version(key, version).await {
                Err(refused) if error_code(&refused) == Some(CURRENT_VERSION) => {
                    self.demote(key, version).await?;
                    match deleted(self.delete_version(key, version).await) {
                        Err(refusal) if refusal.is_rejected() => return Ok(Removal::Hidden { refusal }),
                        answer => answer,
                    }
                }
                answer => deleted(answer),
            },
        };
        answer.map(|()| Removal::Deleted)
    }
}

#[async_trait]
impl ObjectLock for Azure {
    async fn is_enabled(&self) -> Result<bool, ProviderError> {
        let failed = ProviderError::sdk(PROVIDER, "read whether the archive container locks single blobs");
        let headers = self.container.get_properties(None).await.map_err(&failed)?;
        Ok(headers.is_immutable_storage_with_versioning_enabled().map_err(failed)? == Some(true))
    }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> {
        let failed = ProviderError::sdk(PROVIDER, READ);
        let headers = self.properties(key, version).await?.ok_or_else(|| PROVIDER.refuse(key, Refusal::Absent))?;
        let (mode, end, until) = (headers.immutability_policy_mode().map_err(&failed)?, headers.immutability_policy_expires_on().map_err(failed)?, date(until)?);
        match (mode, end) {
            (Some(ImmutabilityPolicyMode::Locked), Some(end)) if end >= until => Ok(()),
            (_, end) => {
                let options = BlobClientSetImmutabilityPolicyOptions { immutability_policy_mode: Some(ImmutabilityPolicyMode::Locked), version_id: version.map(str::to_owned), ..Default::default() };
                let answer = self.container.blob_client(key).set_immutability_policy(&end.map_or(until, |end| end.max(until)), Some(options)).await;
                answer.map(drop).map_err(|source| ProviderError::sdk(PROVIDER, LOCK)(source).mutation())
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn error_code(error: &Error) -> Option<&str> {
    match error.kind() {
        ErrorKind::HttpResponse { error_code, .. } => error_code.as_deref(),
        _ => None,
    }
}

fn deleted(answer: Result<(), Error>) -> Result<(), ProviderError> {
    let failed = |source: Error| {
        let operation = match error_code(&source) {
            Some(code) if code == StorageErrorCode::AuthorizationPermissionMismatch.as_ref() => DELETE_UNAUTHORIZED,
            _ => DELETE,
        };
        ProviderError::sdk(PROVIDER, operation)(source).mutation()
    };
    present(answer.map_err(failed)).map(drop)
}

fn hold(headers: &impl BlobClientGetPropertiesResultHeaders) -> Result<Option<Hold>, ProviderError> {
    let failed = ProviderError::sdk(PROVIDER, READ);
    match headers.legal_hold().map_err(&failed)? {
        Some(true) => Ok(Some(Hold::Indefinite)),
        _ => Ok(headers.immutability_policy_expires_on().map_err(failed)?.map(|date| timestamp(date).map_or(Hold::Indefinite, Hold::Until))),
    }
}

fn timestamp(date: OffsetDateTime) -> Result<Timestamp, jiff::Error> { Timestamp::from_nanosecond(date.unix_timestamp_nanos()) }

fn date(until: Timestamp) -> Result<OffsetDateTime, ProviderError> { OffsetDateTime::from_unix_timestamp(until.as_second()).map_err(ProviderError::sdk(PROVIDER, LOCK)) }
