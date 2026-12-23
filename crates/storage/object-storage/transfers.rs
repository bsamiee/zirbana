use std::collections::HashMap;
use std::path::Path;

use aws_s3_transfer::config::RuntimeConfig;
use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::types::{ChecksumMode, ChecksumStrategy, ChecksumValidation, NotValidatedReason};
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::operation::abort_multipart_upload::AbortMultipartUploadError;
use tokio::runtime::{Handle, RuntimeFlavor};

use crate::client::ObjectStorage;
use crate::errors::{Request, StorageError, has_code, input_error, read_error, write_error};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Upload<'object> {
    pub content_type: &'object str,
    pub metadata: &'object [(&'object str, String)],
    pub create_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedObject {
    pub content_type: Option<String>,
    pub metadata: HashMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn upload(&self, bucket: &str, key: &str, file: &Path, upload: Upload<'_>) -> Result<(), StorageError> {
        const OPERATION: &str = "upload";
        let body = InputStream::from_path(file).map_err(input_error(OPERATION, key))?;
        let request = self.transfer_client(key).await?.upload().bucket(bucket).key(key).content_type(upload.content_type);
        let checksums = (self.s3.config().request_checksum_calculation() != Some(&RequestChecksumCalculation::WhenRequired)).then(ChecksumStrategy::default);
        let transfer = upload
            .metadata
            .iter()
            .fold(request, |request, (name, value)| request.metadata(*name, value))
            .set_if_none_match(upload.create_only.then(|| "*".to_owned()))
            .set_checksum_strategy(checksums)
            .body(body)
            .initiate()
            .map_err(input_error(OPERATION, key))?;
        let failed =
            |error: aws_s3_transfer::error::Error| StorageError::Unconfirmed { request: Request::new(OPERATION, key), status: None, code: error.code().map(str::to_owned), source: Box::new(error) };
        transfer.join().await.map(drop).map_err(failed)
    }

    pub async fn abort_uploads(&self, bucket: &str, prefix: &str, select: impl Fn(&str) -> bool) -> Result<(), StorageError> {
        const OPERATION: &str = "ListMultipartUploads";
        let mut cursor: (Option<String>, Option<String>) = (None, None);
        let mut uploads = Vec::new();
        loop {
            let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix);
            let found = request.set_key_marker(cursor.0.clone()).set_upload_id_marker(cursor.1.clone()).send().await.map_err(read_error(OPERATION, prefix))?;
            let truncated = found.is_truncated();
            uploads.extend(found.uploads.into_iter().flatten().filter_map(|upload| upload.key.zip(upload.upload_id)).filter(|(key, _)| key.starts_with(prefix) && select(key)));
            match truncated {
                Some(true) => {
                    let next = (found.next_key_marker, found.next_upload_id_marker);
                    let advances = next.0.as_deref().is_some_and(|marker| !marker.is_empty()) && next != cursor;
                    advances.ok_or_else(|| StorageError::unreadable(OPERATION, prefix, "a truncated page with no advancing `NextKeyMarker`"))?;
                    cursor = next;
                }
                _ => break,
            }
        }
        for (key, upload) in uploads {
            match self.s3.abort_multipart_upload().bucket(bucket).key(&key).upload_id(upload).send().await {
                Ok(_) => (),
                Err(error) if error.as_service_error().is_some_and(AbortMultipartUploadError::is_no_such_upload) || has_code(&error, "NoSuchUpload") => (),
                Err(error) => return Err(write_error("AbortMultipartUpload", &key)(error)),
            }
        }
        Ok(())
    }

    pub async fn download(&self, bucket: &str, key: &str, file: std::fs::File) -> Result<Option<DownloadedObject>, StorageError> {
        const OPERATION: &str = "download";
        let has_checksums = self.s3.config().response_checksum_validation() != Some(&ResponseChecksumValidation::WhenRequired);
        let request = self.transfer_client(key).await?.download().bucket(bucket).key(key).set_checksum_mode(has_checksums.then_some(ChecksumMode::Enabled));
        let result = match request.write_to_file(file).map_err(input_error(OPERATION, key))?.join().await {
            Ok(result) => result,
            Err(error) if matches!(error.code(), Some("NotFound" | "NoSuchKey")) => return Ok(None),
            Err(error) => return Err(StorageError::Rejected { request: Request::new(OPERATION, key), status: None, code: error.code().map(str::to_owned), source: Box::new(error) }),
        };
        if has_checksums && let ChecksumValidation::NotValidated { reason: NotValidatedReason::Disabled | NotValidatedReason::PartialCoverage, .. } = result.integrity_checks().checksum_validation() {
            return Err(StorageError::unreadable(OPERATION, key, "no checksum over the whole object"));
        }
        let object = &result.object_meta;
        Ok(Some(DownloadedObject { content_type: object.content_type().map(str::to_owned), metadata: object.metadata().cloned().unwrap_or_default() }))
    }

    async fn transfer_client(&self, key: &str) -> Result<&aws_s3_transfer::Client, StorageError> {
        self.transfers
            .get_or_try_init(async || {
                let runtime = match Handle::current().runtime_flavor() {
                    RuntimeFlavor::MultiThread => RuntimeConfig::multi_thread_tokio(),
                    _ => RuntimeConfig::default(),
                };
                let configuration = aws_s3_transfer::Config::builder().s3_config(self.s3.config().to_builder()).runtime_config(runtime).build().map_err(input_error("transfer", key))?;
                Ok(aws_s3_transfer::Client::new(configuration))
            })
            .await
    }
}
