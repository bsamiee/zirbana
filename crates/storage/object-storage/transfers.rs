use core::{error, mem, pin::pin, time::Duration};
use std::error::Report;
use std::io::{self, Read, Seek, SeekFrom};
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
use aws_sdk_s3::primitives::{ByteStream, DateTime, DateTimeFormat, SdkBody};
use aws_sdk_s3::{error::BoxError, error::SdkError, operation::head_object::HeadObjectOutput, types::ObjectLockRetentionMode};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use base64::{Engine, prelude::BASE64_STANDARD};
use futures::future::{Either, FutureExt, join_all, select};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use md5::{Digest, Md5};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, SerializeAs, serde_as};
use tokio::{sync::OnceCell, task::spawn_blocking, time::sleep};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use url::form_urlencoded;
use zirbana_accounts::{Answer, ProviderError, Refusal, aws_sdk, present};

use crate::capabilities::{Capabilities, ObjectProperty};
use crate::objects::{is_missing_object, unique_version};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const MULTIPART_THRESHOLD: ByteSize = ByteSize::mib(16);

const SILENCE: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPERTIES]

struct Seconds;

impl SerializeAs<DateTime> for Seconds {
    fn serialize_as<S>(source: &DateTime, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_i64(source.secs())
    }
}

impl<'wire> DeserializeAs<'wire, DateTime> for Seconds {
    fn deserialize_as<D>(deserializer: D) -> Result<DateTime, D::Error>
    where D: Deserializer<'wire> {
        i64::deserialize(deserializer).map(DateTime::from_secs)
    }
}

macro_rules! properties {
    ($($header:ident),+) => {
        #[serde_as]
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct Properties {
            $(pub $header: Option<String>,)+
            #[serde_as(as = "Option<Seconds>")]
            pub expires: Option<DateTime>,
            pub metadata: BTreeMap<String, String>,
            pub tags: Option<BTreeMap<String, String>>,
        }

        impl Properties {
            pub fn of(head: HeadObjectOutput) -> Result<Self, impl error::Error + Send + Sync + 'static> {
                let expires = head.expires_string.as_deref().map(|expires| DateTime::from_str(expires, DateTimeFormat::HttpDate)).transpose();
                expires.map(|expires| Self { $($header: head.$header,)+ expires, metadata: head.metadata.into_iter().flatten().collect(), tags: None })
            }

            fn set_on(self, request: UploadFluentBuilder) -> UploadFluentBuilder {
                let tags = self.tags.filter(|tags| !tags.is_empty()).map(|tags| form_urlencoded::Serializer::new(String::new()).extend_pairs(tags).finish());
                let metadata = self.metadata.into_iter().collect();
                request$(.${concat(set_, $header)}(self.$header))+.set_expires(self.expires).set_metadata(Some(metadata)).set_tagging(tags)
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
    pub properties: Properties,
    pub condition: Condition,
    pub checksum: Option<String>,
    pub lock: Option<(ObjectLockRetentionMode, DateTime)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uploaded {
    Stored { version: Option<String> },
    PreconditionFailed,
}

pub(crate) struct Contents<'file> {
    pub(crate) path: &'file Path,
    pub(crate) offset: u64,
    pub(crate) length: u64,
}

impl Contents<'_> {
    async fn read(&self) -> io::Result<Vec<u8>> {
        let (path, offset, length) = (self.path.to_owned(), self.offset, usize::try_from(self.length).map_err(io::Error::other)?);
        let reading = move || {
            let (mut file, mut contents) = (fs_err::File::open(path)?, vec![0; length]);
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut contents).map(|()| contents)
        };
        spawn_blocking(reading).await?
    }
}

#[derive(Debug, Clone)]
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

impl Transfers {
    pub(crate) fn with_new_client(&self) -> Self { Self { client: Arc::default(), ..self.clone() } }

    #[cfg(feature = "servers")]
    pub(crate) fn with_own_uploads(&self) -> Self { Self { client: Arc::clone(&self.client), ..Self::default() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    // --- [UPLOADS]

    pub async fn upload(&self, bucket: &str, key: &str, file: &Path, upload: Upload) -> Result<Uploaded, ProviderError> {
        let length = fs_err::metadata(file).map_err(ProviderError::NotSent)?.len();
        let is_locked = upload.lock.is_some();
        let Some(object) = self.put(bucket, key, &Contents { path: file, offset: 0, length }, upload).await? else { return Ok(Uploaded::PreconditionFailed) };
        let version = unique_version(object.version_id()).filter(|_| self.capabilities.keeps_versions()).map(str::to_owned);
        (version.is_some() || !is_locked).then_some(Uploaded::Stored { version }).ok_or_else(|| ProviderError::incomplete(self.provider, key).unconfirmed())
    }

    pub(crate) async fn put(&self, bucket: &str, key: &str, contents: &Contents<'_>, Upload { properties, condition, checksum, lock }: Upload) -> Result<Option<UploadOutput>, ProviderError> {
        self.require(key, properties.admitted(self.capabilities))?;
        self.require(key, lock.as_ref().map(|_| self.capabilities.require_retention()).transpose())?;
        self.require(key, (checksum.is_none() || self.capabilities.checksums).ok_or(Refusal::Unsupported("it compares no checksum of a whole object")))?;
        let strategy = self.capabilities.checksums.then(|| match checksum {
            Some(expected) => ChecksumStrategy::default().with_expected_value(expected),
            None => ChecksumStrategy::default(),
        });
        let condition = match (condition, self.capabilities.conditional_writes.is_requested()) {
            (Condition::Any, _) => Condition::Any,
            (condition, true) => condition,
            (condition, false) if condition.admits(self.head_object(bucket, key, None).await?.as_ref()) => Condition::Any,
            (_, false) => return Ok(None),
        };
        let is_conditional = condition != Condition::Any;
        let body = if self.capabilities.checksums || contents.length >= MULTIPART_THRESHOLD.as_u64() {
            InputStream::read_from().path(contents.path).offset(contents.offset).length(contents.length).build().map_err(self.failed("read the file to upload"))
        } else {
            contents.read().await.map(InputStream::from).map_err(ProviderError::NotSent)
        }?;
        let (mode, until) = lock.unzip();
        let request = condition.set_on(properties.set_on(self.transfer_client().await?.upload().bucket(bucket).key(key).body(body)));
        let request = request.set_object_lock_mode(mode.map(|mode| ObjectLockMode::from(mode.as_str()))).set_object_lock_retain_until_date(until).set_checksum_strategy(strategy);
        match self.send((bucket, key), request).await {
            Ok(object) => Ok(Some(object)),
            Err(error) if is_conditional && is_missing_object(error.code()) => Ok(None),
            Err(error) => match self.upload_error(error) {
                error if is_conditional && error.status() == Some(StatusCode::PRECONDITION_FAILED) => Ok(None),
                error => Err(error),
            },
        }
    }

    async fn send(&self, (bucket, key): (&str, &str), request: UploadFluentBuilder) -> Result<UploadOutput, Error> {
        let cancellation = CancellationToken::new();
        let _caller = cancellation.clone().drop_guard();
        let upload = request.initiate()?;
        let (open, bucket, key) = (Arc::clone(&self.transfers.open), bucket.to_owned(), key.to_owned());
        let sending = async move {
            let ended = finish(upload, cancellation).await;
            let id = ended.as_ref().err().and_then(Error::upload_id).map(str::to_owned);
            open.lock().extend(id.map(|id| OpenUpload { bucket, key, id }));
            ended
        };
        self.transfers.uploads.spawn(sending).await.unwrap_or_else(|stopped| Err(Error::new(ErrorKind::RuntimeError, stopped)))
    }

    pub async fn finished(&self) -> Result<(), ProviderError> {
        self.transfers.uploads.close();
        self.transfers.uploads.wait().await;
        let open = mem::take(&mut *self.transfers.open.lock());
        join_all(open.into_iter().map(|upload| self.end_upload(upload))).await.into_iter().collect()
    }

    async fn end_upload(&self, upload: OpenUpload) -> Result<(), ProviderError> {
        const END: &str = "end an unfinished upload";
        let answer = self.s3.abort_multipart_upload().bucket(&upload.bucket).key(&upload.key).upload_id(&upload.id).send().await;
        present(answer.map_err(self.write_error(END))).map(drop).map_err(|error| {
            let status = error.status();
            let reason = format!("{}/{} keeps the parts of upload {} until `abort_uploads` deletes them: {}", upload.bucket, upload.key, upload.id, Report::new(error));
            self.transfers.open.lock().push(upload);
            Answer { status, ..Answer::default() }.error(self.provider, END, reason)
        })
    }

    fn upload_error(&self, error: Error) -> ProviderError {
        let failed = self.failed("upload the object");
        match (error.kind(), error.operation_name()) {
            (_, Some("CompleteMultipartUpload")) if error.code() == Some("NoSuchUpload") => failed(error).unconfirmed(),
            (_, Some("PutObject" | "CompleteMultipartUpload")) => failed(error).mutation(),
            (ErrorKind::InputInvalid | ErrorKind::IOError, _) | (_, Some("CreateMultipartUpload" | "UploadPart")) => failed(error),
            _ => failed(error).unconfirmed(),
        }
    }

    // --- [DOWNLOADS]

    pub async fn download(&self, bucket: &str, key: &str, version: Option<&str>, file: File) -> Result<Option<DownloadOutput>, ProviderError> {
        let failed = self.failed("download the object");
        let selected = self.object_version(key, version)?;
        let request = self.transfer_client().await?.download().bucket(bucket).key(key).set_version_id(selected).set_checksum_mode(self.checksum_mode());
        let transfer = request.write_to_file(file).map_err(&failed)?;
        match transfer.join().await {
            Ok(output) => self.require_version(key, version, output.object_meta.version_id()).map(|()| Some(output)),
            Err(error) if error.code() == Some("NoSuchBucket") || error.chunk().is_some() => Err(failed(error)),
            Err(error) => present(Err(failed(error))),
        }
    }

    pub(crate) fn checksum_mode(&self) -> Option<ChecksumMode> { self.capabilities.checksums.then_some(ChecksumMode::Enabled) }

    // --- [CLIENT]

    pub(crate) async fn transfer_client(&self) -> Result<&aws_s3_transfer::Client, ProviderError> {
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

    pub(crate) fn failed(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |error| match error.code().and_then(aws_sdk::status).or_else(|| answered(&error)) {
            None => ProviderError::sdk(provider, operation)(error),
            status => Answer { status, ..Answer::default() }.error(provider, operation, error),
        }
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

fn answered(error: &Error) -> Option<StatusCode> {
    fn status<E: error::Error + 'static>(cause: &(dyn error::Error + 'static)) -> Option<StatusCode> {
        let status = cause.downcast_ref::<SdkError<E>>()?.raw_response()?.status();
        (!status.is_success()).then(|| status.into())
    }
    let cause = error::Error::source(error)?;
    let reads =
        [status::<HeadObjectError>, status::<GetObjectError>, status::<PutObjectError>, status::<CreateMultipartUploadError>, status::<UploadPartError>, status::<CompleteMultipartUploadError>];
    reads.into_iter().find_map(|read| read(cause))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use aws_s3_transfer::operation::download::DownloadOutput;
