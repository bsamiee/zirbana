use core::error;
use std::{fs::File, path::Path};

use aws_s3_transfer::config::RuntimeConfig;
use aws_s3_transfer::error::{Error, ErrorKind};
use aws_s3_transfer::types::{ChecksumStrategy, ObjectLockMode};
use aws_s3_transfer::{io::InputStream, operation::download::DownloadOutput};
use aws_sdk_s3::operation::{complete_multipart_upload::CompleteMultipartUploadError, get_object::GetObjectError, head_object::HeadObjectError, put_object::PutObjectError};
use aws_sdk_s3::{error::SdkError, primitives::DateTime, types::ObjectLockRetentionMode};
use futures::future::OptionFuture;
use http::StatusCode;
use tokio::runtime::{Handle, RuntimeFlavor};
use zirbana_accounts::{ProviderError, Refusal, aws_sdk, present};

use crate::objects::Capability;
use crate::s3::ObjectStorage;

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
        (lock.is_none() || self.supports(Capability::ObjectLock)).ok_or_else(|| self.provider.refuse(key, Refusal::Unsupported("it cannot lock an object version")))?;
        let conditional = self.supports(Capability::ConditionalWrite);
        let probe = (create_only && !conditional).then(|| self.head_object(bucket, key, None));
        if OptionFuture::from(probe).await.transpose()?.flatten().is_some() {
            return Ok(Uploaded::Held);
        }
        let failed = self.failed("upload the object");
        let body = InputStream::from_path(file).map_err(&failed)?;
        let request = self.transfer_client().await?.upload().bucket(bucket).key(key).content_type(content_type).body(body);
        let is_locked = lock.is_some();
        let (mode, until) = lock.unzip();
        let transfer = metadata
            .iter()
            .fold(request, |request, (name, value)| request.metadata(*name, value))
            .set_if_none_match((create_only && conditional).then(|| "*".to_owned()))
            .set_object_lock_mode(mode.map(|mode| ObjectLockMode::from(mode.as_str())))
            .set_object_lock_retain_until_date(until)
            .set_checksum_strategy(until.map(|_| ChecksumStrategy::default()))
            .initiate()
            .map_err(&failed)?;
        let uploaded = transfer.join().await.map_err(|error| match (error.kind(), error.operation_name()) {
            (_, Some("PutObject")) => failed(error).mutation(),
            (_, Some("CompleteMultipartUpload")) => failed(error).unconfirmed(),
            (ErrorKind::InputInvalid | ErrorKind::IOError, _) | (_, Some("CreateMultipartUpload" | "UploadPart")) => failed(error),
            _ => failed(error).unconfirmed(),
        });
        match uploaded {
            Ok(stored) => match (stored.version_id.filter(|id| !id.is_empty() && self.supports(Capability::Versions)), is_locked) {
                (version, true) if version.as_deref().is_none_or(|id| id == "null") => Err(ProviderError::incomplete(self.provider, key).unconfirmed()),
                (version, _) => Ok(Uploaded::Stored { version }),
            },
            Err(error) if create_only && conditional && error.status() == Some(StatusCode::PRECONDITION_FAILED) => Ok(Uploaded::Held),
            Err(error) => Err(error),
        }
    }

    pub async fn download(&self, bucket: &str, key: &str, version: Option<&str>, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let failed = self.failed("download the object");
        let selected = self.object_version(key, version)?;
        let transfer = self.transfer_client().await?.download().bucket(bucket).key(key).set_version_id(selected).write_to_file(file).map_err(&failed)?;
        match transfer.join().await {
            Ok(output) => self.require_version(key, version, output.object_meta.version_id()).map(|()| Some(output)),
            Err(error) if error.code() == Some("NoSuchBucket") || error.chunk().is_some() => Err(failed(error)),
            Err(error) => present(Err(failed(error))),
        }
    }

    pub(crate) fn failed(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |error| match error.code().and_then(aws_sdk::status).or_else(|| {
            let cause = error::Error::source(&error)?;
            [response::<HeadObjectError>, response::<GetObjectError>, response::<PutObjectError>, response::<CompleteMultipartUploadError>].into_iter().find_map(|read| read(cause))
        }) {
            None => ProviderError::sdk(provider, operation)(error),
            status => ProviderError::Sdk { provider, operation, status, after: None, source: Box::new(error) },
        }
    }

    pub(crate) async fn transfer_client(&self) -> Result<&aws_s3_transfer::Client, ProviderError> {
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

fn response<E: error::Error + 'static>(cause: &(dyn error::Error + 'static)) -> Option<StatusCode> {
    let status = cause.downcast_ref::<SdkError<E>>()?.raw_response()?.status();
    (!status.is_success()).then(|| status.into())
}
