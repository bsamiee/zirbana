use core::error;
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
use aws_sdk_s3::types::ObjectLockRetentionMode;
use futures::future::OptionFuture;
use http::StatusCode;
use tokio::runtime::{Handle, RuntimeFlavor};
use zirbana_accounts::{Provider, ProviderError, aws_sdk, present};

use crate::client::ObjectStorage;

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
    pub async fn upload(&self, bucket: &str, key: &str, file: &Path, Upload { content_type, metadata, create_only, lock }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        match OptionFuture::from(create_only.then(|| self.head_object(bucket, key))).await {
            Some(Ok(Some(_))) => return Ok(Uploaded::Held),
            Some(Err(error)) if self.provider == Provider::Backblaze || error.status() != Some(StatusCode::FORBIDDEN) => return Err(error),
            _ => (),
        }
        let failed = self.failed("upload the object");
        let body = InputStream::from_path(file).map_err(&failed)?;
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
            .map_err(&failed)?;
        match transfer.join().await {
            Ok(stored) => Ok(Uploaded::Stored { version: stored.version_id().map(str::to_owned) }),
            Err(error) if create_only && error.code() == Some("PreconditionFailed") => Ok(Uploaded::Held),
            Err(error) => Err(match (error.kind(), error.operation_name()) {
                (ErrorKind::InputInvalid | ErrorKind::IOError, _) | (_, Some("CreateMultipartUpload" | "UploadPart")) => failed(error),
                (_, Some("PutObject")) => failed(error).mutation(),
                _ => failed(error).unconfirmed(),
            }),
        }
    }

    pub async fn download(&self, bucket: &str, key: &str, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let failed = self.failed("download the object");
        let transfer = self.transfer_client().await?.download().bucket(bucket).key(key).write_to_file(file).map_err(&failed)?;
        present(transfer.join().await.map_err(failed))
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
