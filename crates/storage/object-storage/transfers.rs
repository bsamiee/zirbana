use core::{error, mem, ops::Range, pin::pin, time::Duration};
use std::error::Report;
use std::sync::{Arc, LazyLock, nonpoison::Mutex};
use std::{collections::BTreeMap, fs::File, path::Path};

use aws_s3_transfer::config::{MemoryConfig, PartSize, RuntimeConfig};
use aws_s3_transfer::error::{Error, ErrorKind};
use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::memory::BufferPool;
use aws_s3_transfer::operation::upload::{UploadHandle, UploadOutput, builders::UploadFluentBuilder};
use aws_s3_transfer::types::{ByteSize, ChecksumMode, ChecksumStrategy, ObjectLockMode};
use aws_sdk_s3::config::{ConfigBag, Intercept, RuntimeComponents, interceptors::BeforeTransmitInterceptorContextMut, timeout::TimeoutConfig};
use aws_sdk_s3::operation::{
    complete_multipart_upload::CompleteMultipartUploadError, create_multipart_upload::CreateMultipartUploadError, get_object::GetObjectError, head_object::HeadObjectError, put_object::PutObjectError,
    upload_part::UploadPartError,
};
use aws_sdk_s3::primitives::{ByteStream, ByteStreamError, DateTime, DateTimeFormat, Length, SdkBody};
use aws_sdk_s3::{error::BoxError, error::SdkError, operation::head_object::HeadObjectOutput, types::ObjectLockRetentionMode};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use aws_smithy_types_convert::date_time::DateTimeExt;
use base64::{Engine, prelude::BASE64_STANDARD};
use futures::future::{Either, FutureExt, join_all, select};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use jiff::Timestamp;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tokio::{sync::OnceCell, time::sleep};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use url::form_urlencoded;
use zirbana_accounts::{Answer, ProviderError, Refusal, Status, aws_sdk, present};

use crate::capabilities::{Capabilities, ObjectProperty};
use crate::objects::{Object, unique_version};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const MULTIPART_THRESHOLD: ByteSize = ByteSize::mib(16);

const SILENCE: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPERTIES]

macro_rules! properties {
    ($($header:ident),+) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct Properties {
            $(pub $header: Option<String>,)+
            pub expires: Option<Timestamp>,
            pub metadata: BTreeMap<String, String>,
            pub tags: Option<BTreeMap<String, String>>,
        }

        impl Properties {
            pub fn of(object: ObjectMetadata) -> Result<Self, BoxError> {
                (object.missing_meta.unwrap_or_default() == 0).ok_or("the store left out metadata that no header can hold")?;
                let expires = object.expires_string.as_deref().map(|expires| Ok::<_, BoxError>(DateTime::from_str(expires, DateTimeFormat::HttpDate)?.to_jiff()?)).transpose()?;
                Ok(Self { $($header: object.$header,)+ expires, metadata: object.metadata.into_iter().flatten().collect(), tags: None })
            }

            fn set_on(self, request: UploadFluentBuilder) -> UploadFluentBuilder {
                let tags = self.tags.filter(|tags| !tags.is_empty()).map(|tags| form_urlencoded::Serializer::new(String::new()).extend_pairs(tags).finish());
                let metadata = self.metadata.into_iter().collect();
                request$(.${concat(set_, $header)}(self.$header))+.set_expires(self.expires.map(DateTime::from_jiff)).set_metadata(Some(metadata)).set_tagging(tags)
            }
        }
    };
}

properties!(content_type, content_encoding, content_disposition, content_language, cache_control, website_redirect_location);

impl Properties {
    pub(crate) fn is_tagged(&self) -> bool { self.tags.as_ref().is_some_and(|tags| !tags.is_empty()) }

    pub(crate) fn admitted(&self, capabilities: Capabilities) -> Result<(), Refusal> {
        (capabilities.keeps(ObjectProperty::Tags) || !self.is_tagged()).ok_or(Refusal::Unsupported("it keeps no object tags"))?;
        (capabilities.keeps(ObjectProperty::WebsiteRedirect) || self.website_redirect_location.is_none()).ok_or(Refusal::Unsupported("it keeps no website redirects"))
    }
}

// --- [UPLOADS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Condition {
    #[default]
    Any,
    Absent,
    Matches(String),
}

impl Condition {
    fn admits(&self, current: Option<&HeadObjectOutput>) -> bool {
        match self {
            Self::Any => true,
            Self::Absent => current.is_none(),
            Self::Matches(etag) => current.and_then(HeadObjectOutput::e_tag) == Some(etag.as_str()),
        }
    }

    fn set_on(self, request: UploadFluentBuilder) -> UploadFluentBuilder {
        match self {
            Self::Any => request,
            Self::Absent => request.set_if_none_match(Some("*".to_owned())),
            Self::Matches(etag) => request.set_if_match(Some(etag)),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Upload {
    pub section: Option<Range<u64>>,
    pub properties: Properties,
    pub condition: Condition,
    pub checksum: Option<String>,
    pub lock: Option<(ObjectLockRetentionMode, Timestamp)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uploaded {
    Stored { version: Option<String> },
    PreconditionFailed,
}

#[derive(Debug)]
struct OpenUpload {
    bucket: String,
    key: String,
    id: String,
}

// --- [CLIENT]

#[derive(Debug)]
struct ContentMd5;

impl Intercept for ContentMd5 {
    fn name(&self) -> &'static str { stringify!(ContentMd5) }

    fn modify_before_retry_loop(&self, context: &mut BeforeTransmitInterceptorContextMut<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        let request = context.request_mut();
        if request.method() == Method::PUT.as_str() {
            let body = request.body().try_clone().and_then(|body| ByteStream::new(body).collect().now_or_never()).ok_or("the contents of the request are not in memory")?;
            request.headers_mut().insert("content-md5", BASE64_STANDARD.encode(Md5::digest(body?.into_bytes())));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Attended(SharedHttpConnector);

impl HttpConnector for Attended {
    fn call(&self, mut request: HttpRequest) -> HttpConnectorFuture {
        let sent = CancellationToken::new();
        let sending = Arc::new(sent.clone().drop_guard());
        let attended = move |body: SdkBody| {
            let sending = Arc::clone(&sending);
            SdkBody::from_body_1_x(body.map_frame(move |frame| {
                _ = &sending;
                frame
            }))
        };
        *request.body_mut() = request.take_body().map_preserve_contents(attended);
        let answering = self.0.call(request);
        HttpConnectorFuture::new(async move {
            let silent = sent.cancelled().then(|()| sleep(SILENCE));
            match select(pin!(answering), pin!(silent)).await {
                Either::Left((answer, _)) => answer,
                Either::Right(((), _)) => Err(ConnectorError::timeout(format!("the store received a whole request and gave no answer for {} seconds", SILENCE.as_secs()).into())),
            }
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Transfers {
    client: Arc<OnceCell<aws_s3_transfer::Client>>,
    uploads: TaskTracker,
    open: Arc<Mutex<Vec<OpenUpload>>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Object<'_> {
    // --- [UPLOADS]

    pub async fn upload(self, file: &Path, Upload { section, properties, condition, checksum, lock }: Upload) -> Result<Uploaded, ProviderError> {
        let (Self { storage, bucket, key, version }, capabilities) = (self, self.storage.capabilities);
        let requirements = [
            version.is_none().ok_or(Refusal::Invalid("its store chooses the version of an upload")),
            properties.admitted(capabilities),
            lock.as_ref().map_or(Ok(()), |_| capabilities.require_retention().map(drop)),
            (checksum.is_none() || capabilities.checksums).ok_or(Refusal::Unsupported("it compares no checksum of a whole object")),
        ];
        storage.require(self, requirements.into_iter().collect::<Result<(), _>>())?;
        let Range { start, end } = match section {
            Some(section) => section,
            None => 0..fs_err::metadata(file).map_err(ProviderError::NotSent)?.len(),
        };
        let condition = match (condition, capabilities.conditional_writes.is_requested()) {
            (Condition::Any, _) => Condition::Any,
            (condition, true) => condition,
            (condition, false) if condition.admits(self.head().await?.as_ref()) => Condition::Any,
            (_, false) => return Ok(Uploaded::PreconditionFailed),
        };
        let (is_conditional, length) = (condition != Condition::Any, end.saturating_sub(start));
        let body = if capabilities.checksums || length >= MULTIPART_THRESHOLD.as_u64() {
            InputStream::read_from().path(file).offset(start).length(length).build().map_err(|error| self.failed(error))?
        } else {
            let unread = |error: ByteStreamError| ProviderError::NotSent(error.into());
            let section = ByteStream::read_from().path(file).offset(start).length(Length::Exact(length)).build().await.map_err(unread)?;
            section.collect().await.map_err(unread)?.into_bytes().into()
        };
        let strategy = capabilities.checksums.then(|| checksum.into_iter().fold(ChecksumStrategy::default(), ChecksumStrategy::with_expected_value));
        let (mode, until) = lock.unzip();
        let is_locked = mode.is_some();
        let request = condition.set_on(properties.set_on(storage.transfer_client().await?.upload().bucket(bucket).key(key).body(body)));
        let request =
            request.set_object_lock_mode(mode.map(|mode| ObjectLockMode::from(mode.as_str()))).set_object_lock_retain_until_date(until.map(DateTime::from_jiff)).set_checksum_strategy(strategy);
        match self.send(request).await.map_err(|error| self.upload_error(error)) {
            Ok(object) => {
                let version = unique_version(object.version_id()).filter(|_| capabilities.keeps_versions()).map(str::to_owned);
                (version.is_some() || !is_locked).then_some(Uploaded::Stored { version }).ok_or_else(|| ProviderError::incomplete(storage.provider, self).unconfirmed())
            }
            Err(error) if is_conditional && error.is_rejected() && matches!(error.status(), Status::Absent | Status::Changed) => Ok(Uploaded::PreconditionFailed),
            Err(error) => Err(error),
        }
    }

    async fn send(self, request: UploadFluentBuilder) -> Result<UploadOutput, Error> {
        let cancellation = CancellationToken::new();
        let _caller = cancellation.clone().drop_guard();
        let upload = request.initiate()?;
        let (open, bucket, key) = (Arc::clone(&self.storage.transfers.open), self.bucket.to_owned(), self.key.to_owned());
        let sending = async move {
            let ended = finish(upload, cancellation).await;
            let id = ended.as_ref().err().and_then(Error::upload_id).map(str::to_owned);
            open.lock().extend(id.map(|id| OpenUpload { bucket, key, id }));
            ended
        };
        self.storage.transfers.uploads.spawn(sending).await.unwrap_or_else(|stopped| Err(Error::new(ErrorKind::RuntimeError, stopped)))
    }

    fn upload_error(self, error: Error) -> ProviderError {
        match (error.kind(), error.operation_name()) {
            _ if error.code() == Some("NoSuchUpload") => self.failed(error).unconfirmed(),
            (_, Some("PutObject" | "CompleteMultipartUpload")) => self.failed(error).mutation(),
            (ErrorKind::InputInvalid | ErrorKind::IOError, _) | (_, Some("CreateMultipartUpload" | "UploadPart")) => self.failed(error),
            _ => self.failed(error).unconfirmed(),
        }
    }

    // --- [DOWNLOADS]

    pub async fn download(self, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let (Self { storage, bucket, key, .. }, checksums) = (self, self.storage.capabilities.checksums.then_some(ChecksumMode::Enabled));
        let request = storage.transfer_client().await?.download().bucket(bucket).key(key).set_version_id(self.selected()?).set_checksum_mode(checksums);
        let transfer = request.write_to_file(file).map_err(|error| self.failed(error))?;
        let Some(output) = present(transfer.join().await.map_err(|error| self.failed(error)))? else { return Ok(None) };
        self.confirm(output.object_meta.version_id()).map(|()| Some(output))
    }

    // --- [ERRORS]

    fn failed(self, error: Error) -> ProviderError {
        let code = error.code().map(str::to_owned);
        let status = code.as_deref().and_then(aws_sdk::status).or_else(|| answered(&error));
        let answer = status.map_or_else(|| Answer::of(&error), Answer::from);
        let operation = format!("complete {}", error.operation_name().unwrap_or("the transfer"));
        self.describe(code.as_deref(), answer.error(self.storage.provider, operation, error))
    }
}

impl ObjectStorage {
    pub async fn finished(&self) -> Result<(), ProviderError> {
        self.transfers.uploads.close();
        self.transfers.uploads.wait().await;
        let open = mem::take(&mut *self.transfers.open.lock());
        join_all(open.into_iter().map(|upload| self.end_upload(upload))).await.into_iter().collect()
    }

    async fn end_upload(&self, upload: OpenUpload) -> Result<(), ProviderError> {
        let answer = self.write(self.s3.abort_multipart_upload().bucket(&upload.bucket).key(&upload.key).upload_id(&upload.id).send()).await;
        present(answer).map(drop).map_err(|error| {
            let status = error.status();
            let reason = format!("{}/{} keeps the parts of upload {} until `abort_uploads` deletes them: {}", upload.bucket, upload.key, upload.id, Report::new(error));
            self.transfers.open.lock().push(upload);
            Answer::from(status).error(self.provider, "end an unfinished upload", reason)
        })
    }

    async fn transfer_client(&self) -> Result<&aws_s3_transfer::Client, ProviderError> {
        static MEMORY: LazyLock<MemoryConfig> = LazyLock::new(|| BufferPool::builder().build().map_or(MemoryConfig::Auto, MemoryConfig::Explicit));
        self.transfers
            .client
            .get_or_try_init(async || {
                let unlimited = TimeoutConfig::builder().disable_operation_timeout().disable_operation_attempt_timeout().build();
                let transport = self.s3.config().http_client().unwrap_or_else(aws_sdk::http_client);
                let attended = http_client_fn(move |settings, components| SharedHttpConnector::new(Attended(transport.http_connector(settings, components))));
                let requests = self.s3.config().to_builder().timeout_config(unlimited).http_client(attended);
                let requests = if self.capabilities.checksums { requests } else { requests.interceptor(ContentMd5) };
                let configuration = aws_s3_transfer::Config::builder().s3_config(requests).runtime_config(RuntimeConfig::multi_thread_tokio()).memory(MEMORY.clone());
                configuration
                    .multipart_threshold(PartSize::Target(MULTIPART_THRESHOLD))
                    .build()
                    .map(aws_s3_transfer::Client::new)
                    .map_err(ProviderError::sdk(self.provider, "start the transfer client"))
            })
            .await
    }
}

async fn finish(upload: UploadHandle, caller: CancellationToken) -> Result<UploadOutput, Error> {
    const CHECK: Duration = Duration::from_millis(5);
    let mut checks = tokio::time::interval(CHECK);
    let ended = async {
        while !upload.status().is_terminal() {
            checks.tick().await;
        }
    };
    match caller.run_until_cancelled(ended).await {
        Some(()) => upload.join().await,
        None => upload.abort().await.and_then(|_| Err(Error::new(ErrorKind::OperationCancelled, "nobody waits for the upload any more"))),
    }
}

fn answered(error: &Error) -> Option<Status> {
    fn status<E: error::Error + 'static>(cause: &(dyn error::Error + 'static)) -> Option<Status> {
        let status = cause.downcast_ref::<SdkError<E>>()?.raw_response()?.status();
        (!status.is_success()).then(|| StatusCode::from(status).into())
    }
    let cause = error::Error::source(error)?;
    let reads =
        [status::<HeadObjectError>, status::<GetObjectError>, status::<PutObjectError>, status::<CreateMultipartUploadError>, status::<UploadPartError>, status::<CompleteMultipartUploadError>];
    reads.into_iter().find_map(|read| read(cause))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use aws_s3_transfer::operation::download::{DownloadOutput, ObjectMetadata};
