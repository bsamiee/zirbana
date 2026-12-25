use core::error;
use core::future::ready;
use core::num::NonZero;
use std::fs::File;
use std::path::Path;

use aws_s3_transfer::config::RuntimeConfig;
use aws_s3_transfer::error::{Error, ErrorKind};
use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::operation::download::DownloadOutput;
use aws_s3_transfer::types::{ChecksumStrategy, ObjectLockMode};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::operation::abort_multipart_upload::AbortMultipartUploadError;
use aws_sdk_s3::operation::complete_multipart_upload::CompleteMultipartUploadError;
use aws_sdk_s3::operation::create_multipart_upload::CreateMultipartUploadError;
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::operation::head_object::HeadObjectError;
use aws_sdk_s3::operation::put_object::PutObjectError;
use aws_sdk_s3::operation::upload_part::UploadPartError;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{MultipartUpload, ObjectLockRetentionMode, Part};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use tokio::runtime::{Handle, RuntimeFlavor};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, aws_sdk};

use crate::client::{ObjectStorage, has_code};

// --- [VALUES] --------------------------------------------------------------------------

const UPLOAD: &str = "upload the object";

const DOWNLOAD: &str = "download the object";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Upload<'object> {
    pub content_type: &'object str,
    pub metadata: &'object [(&'object str, String)],
    pub create_only: bool,
    pub lock: Option<(ObjectLockRetentionMode, DateTime)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uploaded {
    Stored { version: Option<String> },
    Held,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn upload(&self, bucket: &str, key: &str, file: &Path, upload: Upload<'_>) -> Result<Uploaded, ProviderError> {
        match OptionFuture::from(upload.create_only.then(|| self.head_object(bucket, key))).await {
            Some(Ok(Some(_))) => Ok(Uploaded::Held),
            Some(Err(error)) if self.provider == Provider::Backblaze || error.status() != Some(StatusCode::FORBIDDEN) => Err(error),
            _ => self.send(bucket, key, file, upload).await,
        }
    }

    async fn send(&self, bucket: &str, key: &str, file: &Path, Upload { content_type, metadata, create_only, lock }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        let body = InputStream::from_path(file).map_err(self.failed(UPLOAD))?;
        let request = self.transfer_client().await?.upload().bucket(bucket).key(key).content_type(content_type).body(body);
        let (mode, until) = lock.unzip();
        let transfer = metadata
            .iter()
            .fold(request, |request, (name, value)| request.metadata(*name, value))
            .set_if_none_match((create_only && self.provider != Provider::Backblaze).then(|| "*".to_owned()))
            .set_object_lock_mode(mode.map(|mode| ObjectLockMode::from(mode.as_str())))
            .set_object_lock_retain_until_date(until)
            .set_checksum_strategy(until.map(|_| ChecksumStrategy::default()))
            .initiate()
            .map_err(self.failed(UPLOAD))?;
        match transfer.join().await {
            Ok(stored) => Ok(Uploaded::Stored { version: stored.version_id().map(str::to_owned) }),
            Err(error) if create_only && error.code() == Some("PreconditionFailed") => Ok(Uploaded::Held),
            Err(error) => {
                let is_absent = matches!(error.kind(), ErrorKind::InputInvalid | ErrorKind::IOError) || matches!(error.operation_name(), Some("CreateMultipartUpload" | "UploadPart"));
                let failed = self.failed(UPLOAD)(error);
                Err(if is_absent { failed } else { failed.unconfirmed() })
            }
        }
    }

    pub async fn abort_uploads(
        &self,
        bucket: &str,
        prefix: &str,
        select: impl Fn(&str, DateTime) -> bool,
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(MultipartUpload, ProviderError)>, ProviderError> {
        const LIST: &str = "list the unfinished uploads of the bucket";
        let listed = pages(self.provider, (None::<String>, None::<String>), async |(key, upload)| {
            let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix).set_key_marker(key).set_upload_id_marker(upload);
            let page = request.send().await.map_err(self.read_error(LIST))?;
            let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_upload_id_marker));
            Ok((page.uploads.unwrap_or_default(), self.next(LIST, page.is_truncated, marker)))
        });
        let uploads = listed.map_ok(|uploads| stream::iter(uploads.into_iter().map(Ok))).try_flatten();
        let named = uploads.try_filter(|upload| ready(upload.key().is_none_or(|key| key.starts_with(prefix)))).try_collect::<Vec<_>>().await?;
        let ended = stream::iter(named).map(async |upload| {
            let ended = self.abort_upload(bucket, &upload, &select).await;
            ended.err().map(|error| (upload, error))
        });
        Ok(ended.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }

    async fn abort_upload(&self, bucket: &str, upload: &MultipartUpload, select: impl Fn(&str, DateTime) -> bool) -> Result<(), ProviderError> {
        const ENDED: &str = "NoSuchUpload";
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {bucket}/{}", upload.key().unwrap_or_default()));
        let (key, id) = upload.key().zip(upload.upload_id()).ok_or_else(incomplete)?;
        let parts = match self.s3.list_parts().bucket(bucket).key(key).upload_id(id).into_paginator().items().send().try_collect().await {
            Err(error) if has_code(&error, ENDED) => return Ok(()),
            parts => parts.map_err(self.read_error("list the parts of the unfinished upload")).map_err(ProviderError::unread(format_args!("{bucket}/{key}")))?,
        };
        let received = parts.iter().map(Part::last_modified).max().unwrap_or_else(|| upload.initiated()).ok_or_else(incomplete)?;
        if !select(key, *received) {
            return Ok(());
        }
        match self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await {
            Err(error) if !has_code(&error, ENDED) => Err(self.write_error("abort the unfinished upload")(error.map_service_error(|error| {
                let reason = format!("{key}: {}", error.meta().message().unwrap_or("the store gave no reason"));
                AbortMultipartUploadError::generic(error.meta().clone().into_builder().message(reason).build())
            }))),
            _ => Ok(()),
        }
    }

    pub async fn download(&self, bucket: &str, key: &str, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let transfer = self.transfer_client().await?.download().bucket(bucket).key(key).write_to_file(file).map_err(self.failed(DOWNLOAD))?;
        match transfer.join().await {
            Err(error) if matches!(error.code(), Some("NotFound" | "NoSuchKey")) => Ok(None),
            written => written.map(Some).map_err(self.failed(DOWNLOAD)),
        }
    }

    fn failed(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |error| {
            let answers: [fn(&(dyn error::Error + 'static)) -> Option<StatusCode>; _] = [
                answered::<HeadObjectError>,
                answered::<GetObjectError>,
                answered::<PutObjectError>,
                answered::<CreateMultipartUploadError>,
                answered::<UploadPartError>,
                answered::<CompleteMultipartUploadError>,
            ];
            let status = error.code().and_then(aws_sdk::status).or_else(|| error::Error::source(&error).and_then(|source| answers.into_iter().find_map(|answer| answer(source))));
            ProviderError::Sdk { provider, operation, status, after: None, source: Box::new(error) }
        }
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

fn answered<E: error::Error + 'static>(source: &(dyn error::Error + 'static)) -> Option<StatusCode> {
    StatusCode::from_u16(source.downcast_ref::<SdkError<E>>()?.raw_response()?.status().as_u16()).ok()
}
