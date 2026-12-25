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
use aws_sdk_s3::operation::head_object::HeadObjectError;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{MultipartUpload, ObjectLockRetentionMode, Part};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use tokio::runtime::{Handle, RuntimeFlavor};
use zirbana_accounts::{Provider, ProviderError, aws_sdk, present};

use crate::client::{ObjectStorage, named};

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
            Err(error) => Err(match (error.kind(), error.operation_name()) {
                (ErrorKind::InputInvalid | ErrorKind::IOError, _) | (_, Some("CreateMultipartUpload" | "UploadPart")) => self.failed(UPLOAD)(error),
                (_, Some("PutObject")) => self.failed(UPLOAD)(error).mutation(),
                _ => self.failed(UPLOAD)(error).unconfirmed(),
            }),
        }
    }

    pub async fn abort_uploads(
        &self,
        bucket: &str,
        prefix: &str,
        select: impl Fn(&str, DateTime) -> bool,
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(MultipartUpload, ProviderError)>, ProviderError> {
        let listed = self.list_uploads(bucket, prefix).try_collect::<Vec<_>>().await?;
        let ended = stream::iter(listed).map(async |upload| {
            let ended = self.abort_upload(bucket, &upload, &select).await;
            ended.err().map(|error| (upload, error))
        });
        Ok(ended.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }

    async fn abort_upload(&self, bucket: &str, upload: &MultipartUpload, select: impl Fn(&str, DateTime) -> bool) -> Result<(), ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {bucket}/{}", upload.key().unwrap_or_default()));
        let (key, id) = upload.key().zip(upload.upload_id()).ok_or_else(incomplete)?;
        let parts = self.s3.list_parts().bucket(bucket).key(key).upload_id(id).into_paginator().items().send().try_collect().await;
        let parts = parts.map_err(|error| self.read_error("list the parts of the unfinished upload")(named(key, error)));
        let received = present(parts)?.map(|parts| parts.iter().map(Part::last_modified).max().unwrap_or_else(|| upload.initiated()).copied().ok_or_else(incomplete));
        match received.transpose()? {
            Some(received) if select(key, received) => {
                let answer = self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await;
                present(answer.map_err(|error| self.write_error("abort the unfinished upload")(named(key, error)))).map(drop)
            }
            _ => Ok(()),
        }
    }

    pub async fn download(&self, bucket: &str, key: &str, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let transfer = self.transfer_client().await?.download().bucket(bucket).key(key).write_to_file(file).map_err(self.failed(DOWNLOAD))?;
        present(transfer.join().await.map_err(self.failed(DOWNLOAD)))
    }

    fn failed(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |error| {
            let unexplained = || StatusCode::from_u16(error::Error::source(&error)?.downcast_ref::<SdkError<HeadObjectError>>()?.raw_response()?.status().as_u16()).ok();
            match error.code().and_then(aws_sdk::status).or_else(unexplained) {
                None => ProviderError::sdk(provider, operation)(error),
                status => ProviderError::Sdk { provider, operation, status, after: None, source: Box::new(error) },
            }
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
