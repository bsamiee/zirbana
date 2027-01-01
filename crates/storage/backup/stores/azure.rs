use core::{fmt, num::NonZero};
use std::{collections::HashMap, fs::File, sync::Arc};

use async_trait::async_trait;
use azure_core::{
    credentials::TokenCredential,
    error::{Error, ErrorKind},
    http::{Body, Etag, NoFormat, Response, StatusCode, Url},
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
use zirbana_accounts::azure::PROVIDER;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

use super::{Backend, DELETE, DOWNLOAD, Hold, LIST, Object, ObjectVersion, READ, RECORD, Store, UPLOAD, Upload, Versions, streams::write_to};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_PARTS: NonZero<usize> = NonZero::new(4).unwrap();
const LOCK: &str = "lock the archive";

// --- [TYPES] ---------------------------------------------------------------------------

struct Azure {
    container: BlobContainerClient,
}

impl Azure {
    async fn properties(&self, key: &str, version: Option<&str>) -> Result<Option<Response<BlobClientGetPropertiesResult, NoFormat>>, ProviderError> {
        let options = BlobClientGetPropertiesOptions { version_id: version.map(str::to_owned), ..Default::default() };
        present(self.container.blob_client(key).get_properties(Some(options)).await.map_err(ProviderError::sdk(PROVIDER, READ)))
    }

    async fn delete(&self, key: &str, version: Option<&str>, if_match: Option<Etag>) -> Result<(), Error> {
        let delete_snapshots = version.is_none().then_some(DeleteSnapshotsOptionType::Include);
        let options = BlobClientDeleteOptions { version_id: version.map(str::to_owned), if_match, delete_snapshots, ..Default::default() };
        self.container.blob_client(key).delete(Some(options)).await.map(drop)
    }

    async fn demote(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let Some(headers) = self.properties(key, version).await? else { return Ok(()) };
        let is_held = hold(&headers)?.is_some_and(|hold| hold.is_active(Timestamp::now()));
        (!is_held).ok_or_else(|| PROVIDER.refuse(key, Refusal::State("a retention policy or legal hold keeps it")))?;
        let if_match = headers.etag().map_err(ProviderError::sdk(PROVIDER, READ))?.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        match self.delete(key, None, Some(if_match)).await {
            Err(replaced) if replaced.http_status() == Some(StatusCode::PreconditionFailed) => Ok(()),
            answer => deleted(answer),
        }
    }
}

impl fmt::Debug for Azure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Azure").field("container", &self.container.url().as_str()).finish() }
}

#[async_trait]
impl Backend for Azure {
    fn provider(&self) -> Provider { PROVIDER }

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
                ObjectVersion::new(PROVIDER, prefix, blob.name, blob.version_id, received)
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
                    record: headers.metadata().map_err(failed)?.remove(RECORD),
                    hold: hold(&headers)?,
                })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, record, retain_until }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        const MIN_BLOCK_BYTES: u64 = 4 << 20;
        const MAX_BLOCKS: u64 = 50_000;
        const MAX_METADATA_BYTES: usize = 8 << 10;
        let is_admitted = record.as_ref().is_none_or(|record| RECORD.len() + record.len() <= MAX_METADATA_BYTES);
        is_admitted.ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its description does not fit into the 8 KiB of metadata of a blob")))?;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?;
        let bytes = file.metadata().await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?.len();
        let body = FileStream::builder(file.into_parts().0).build().await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?;
        let options = BlobClientUploadOptions {
            blob_content_type: Some(content_type.to_owned()),
            metadata: record.map(|record| HashMap::from([(RECORD.to_owned(), record)])),
            immutability_policy_expiry: retain_until.map(date).transpose()?,
            immutability_policy_mode: retain_until.map(|_| ImmutabilityPolicyMode::Locked),
            parallel: Some(CONCURRENT_PARTS),
            partition_size: NonZero::new(bytes.div_ceil(MAX_BLOCKS).max(MIN_BLOCK_BYTES)),
            ..Default::default()
        };
        let answer = self.container.blob_client(key).upload(Body::from(body).into(), Some(options.if_not_exists())).await;
        answer.map(|stored| Uploaded::Stored { version: stored.version_id }).map_err(|source| ProviderError::sdk(PROVIDER, UPLOAD)(source).mutation())
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        let options = BlobClientDownloadOptions { version_id: version.map(str::to_owned), parallel: Some(CONCURRENT_PARTS), ..Default::default() };
        let answer = self.container.blob_client(key).download(Some(options)).await;
        let Some(blob) = present(answer.map_err(ProviderError::sdk(PROVIDER, DOWNLOAD)))? else { return Ok(false) };
        write_to(file, blob.body, PROVIDER).await
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        const CURRENT_VERSION: &str = "OperationNotAllowedOnRootBlob";
        (version != Some("")).ok_or_else(|| PROVIDER.refuse(key, Refusal::Invalid("its version is empty")))?;
        let removed = match self.delete(key, version, None).await {
            Err(refused) if error_code(&refused) == Some(CURRENT_VERSION) => {
                self.demote(key, version).await?;
                deleted(self.delete(key, version, None).await).map_err(ProviderError::unconfirmed)
            }
            answer => deleted(answer),
        };
        removed.map_err(ProviderError::about(key))
    }

    async fn has_object_lock(&self) -> Result<bool, ProviderError> {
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

impl Store {
    pub fn azure(endpoint: &str, container: &str, credential: Arc<dyn TokenCredential>) -> Result<Self, ProviderError> {
        let endpoint = Url::parse(endpoint).map_err(ProviderError::sdk(PROVIDER, "address the archive container"))?;
        let service = BlobServiceClient::new(endpoint, Some(credential), None).map_err(ProviderError::sdk(PROVIDER, "open the archive container"))?;
        Ok(Self::new(Azure { container: service.blob_container_client(container) }))
    }
}

fn error_code(error: &Error) -> Option<&str> {
    match error.kind() {
        ErrorKind::HttpResponse { error_code, .. } => error_code.as_deref(),
        _ => None,
    }
}

fn deleted(answer: Result<(), Error>) -> Result<(), ProviderError> {
    const DELETE_UNAUTHORIZED: &str =
        "delete the archive. In a container that keeps versions its login needs the action `blobs/deleteBlobVersion/action`, which the role `Storage Blob Data Owner` has";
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
