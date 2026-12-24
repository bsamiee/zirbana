use core::future::ready;
use std::collections::HashMap;
use std::path::Path;

use aws_s3_transfer::config::RuntimeConfig;
use aws_s3_transfer::error::{Error, ErrorKind};
use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::types::{ChecksumMode, ChecksumStrategy, ChecksumValidation, NotValidatedReason, ObjectLockMode};
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::operation::abort_multipart_upload::AbortMultipartUploadError;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::MultipartUpload;
use futures::{TryStreamExt, stream};
use tokio::runtime::{Handle, RuntimeFlavor};
use zirbana_accounts::http::pages;
use zirbana_accounts::{ProviderError, aws_sdk};

use crate::client::{ObjectStorage, has_code};

// --- [VALUES] --------------------------------------------------------------------------

const UPLOAD: &str = "upload the object";

const DOWNLOAD: &str = "download the object";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Upload<'object> {
    pub content_type: &'object str,
    pub metadata: &'object [(&'object str, String)],
    pub create_only: bool,
    pub retain_until: Option<DateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedObject {
    pub content_type: Option<String>,
    pub metadata: HashMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn upload(&self, bucket: &str, key: &str, file: &Path, upload: Upload<'_>) -> Result<(), ProviderError> {
        let Upload { content_type, metadata, create_only, retain_until } = upload;
        let body = InputStream::from_path(file).map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let request = self.transfer_client().await?.upload().bucket(bucket).key(key).content_type(content_type);
        let sends_checksum = retain_until.is_some() || self.s3.config().request_checksum_calculation() != Some(&RequestChecksumCalculation::WhenRequired);
        let transfer = metadata
            .iter()
            .fold(request, |request, (name, value)| request.metadata(*name, value))
            .set_if_none_match(create_only.then(|| "*".to_owned()))
            .set_object_lock_mode(retain_until.map(|_| ObjectLockMode::Governance))
            .set_object_lock_retain_until_date(retain_until)
            .set_checksum_strategy(sends_checksum.then(ChecksumStrategy::default))
            .body(body)
            .initiate()
            .map_err(|error| self.failed(UPLOAD, error))?;
        transfer.join().await.map(drop).map_err(|error| {
            let is_rejected = error.code() == Some("PreconditionFailed") || matches!(error.kind(), ErrorKind::InputInvalid);
            let failed = self.failed(UPLOAD, error);
            if is_rejected { failed } else { failed.unconfirmed() }
        })
    }

    pub async fn abort_uploads(&self, bucket: &str, prefix: &str, select: impl Fn(&MultipartUpload) -> bool) -> Result<(), ProviderError> {
        const LIST: &str = "list the unfinished uploads of the bucket";
        let listed = pages(self.provider, (None::<String>, None::<String>), async |(key, upload)| {
            let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix).set_key_marker(key).set_upload_id_marker(upload);
            let page = request.send().await.map_err(self.read_error(LIST))?;
            let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_upload_id_marker));
            Ok((page.uploads.unwrap_or_default(), self.next(LIST, page.is_truncated, marker)))
        });
        let uploads = listed.map_ok(|uploads| stream::iter(uploads.into_iter().map(Ok))).try_flatten();
        let selected = uploads.try_filter(|upload| ready(upload.key().is_some_and(|key| key.starts_with(prefix)) && select(upload))).try_collect::<Vec<_>>().await?;
        for upload in selected {
            match self.s3.abort_multipart_upload().bucket(bucket).set_key(upload.key).set_upload_id(upload.upload_id).send().await {
                Ok(_) => {}
                Err(error) if error.as_service_error().is_some_and(AbortMultipartUploadError::is_no_such_upload) || has_code(&error, "NoSuchUpload") => {}
                Err(error) => return Err(self.write_error("abort the unfinished upload")(error)),
            }
        }
        Ok(())
    }

    pub async fn download(&self, bucket: &str, key: &str, file: std::fs::File) -> Result<Option<DownloadedObject>, ProviderError> {
        let has_checksums = self.s3.config().response_checksum_validation() != Some(&ResponseChecksumValidation::WhenRequired);
        let request = self.transfer_client().await?.download().bucket(bucket).key(key).set_checksum_mode(has_checksums.then_some(ChecksumMode::Enabled));
        let result = match request.write_to_file(file).map_err(|error| self.failed(DOWNLOAD, error))?.join().await {
            Err(error) if matches!(error.code(), Some("NotFound" | "NoSuchKey")) => return Ok(None),
            result => result.map_err(|error| self.failed(DOWNLOAD, error))?,
        };
        if has_checksums && let ChecksumValidation::NotValidated { reason: NotValidatedReason::Disabled | NotValidatedReason::PartialCoverage, .. } = result.integrity_checks().checksum_validation() {
            return Err(ProviderError::sdk(self.provider, DOWNLOAD)("the store keeps no checksum over the whole object"));
        }
        let object = &result.object_meta;
        Ok(Some(DownloadedObject { content_type: object.content_type().map(str::to_owned), metadata: object.metadata().cloned().unwrap_or_default() }))
    }

    fn failed(&self, operation: &'static str, error: Error) -> ProviderError {
        ProviderError::Sdk { provider: self.provider, operation, status: error.code().and_then(aws_sdk::status), after: None, source: Box::new(error) }
    }

    async fn transfer_client(&self) -> Result<&aws_s3_transfer::Client, ProviderError> {
        self.transfers
            .get_or_try_init(async || {
                let runtime = match Handle::current().runtime_flavor() {
                    RuntimeFlavor::MultiThread => RuntimeConfig::multi_thread_tokio(),
                    _ => RuntimeConfig::default(),
                };
                let configuration = aws_s3_transfer::Config::builder().s3_config(self.s3.config().to_builder()).runtime_config(runtime).build();
                configuration.map(aws_s3_transfer::Client::new).map_err(ProviderError::sdk(self.provider, "start the transfer client"))
            })
            .await
    }
}
