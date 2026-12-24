use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, iter};
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::SdkBody;
use futures::stream::{self, StreamExt};
use hmac_sha256::Hash;
use http::request::Parts;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::net::TcpListener;
use tokio::task::{JoinSet, yield_now};
use uuid::{Uuid, uuid};
use zirbana_backup::{Archive, ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage, StorageError};

// --- [VALUES] --------------------------------------------------------------------------

const ID: Uuid = uuid!("0198c0de-5a1e-7c3b-9d42-6f1e2a3b4c5d");
const BLOCK: usize = 64 * 1024;
const LENGTH: usize = 3 * BLOCK + 1;
const SOURCE: HeaderName = HeaderName::from_static("x-amz-meta-source");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    WriteLost,
    WriteRefused,
    RepliesLost,
    RetryRefused,
    ReadRefused,
    BucketMissing,
    BodyCut,
}

#[derive(Clone, PartialEq, Eq, derive_more::Debug)]
struct Object {
    fields: HeaderMap,
    #[debug("{} bytes with SHA-256 {}", body.len(), hex::encode(Hash::hash(body)))]
    body: Bytes,
}

impl Object {
    fn with(mut self, name: HeaderName, value: &'static str) -> Self {
        self.fields.insert(name, HeaderValue::from_static(value));
        self
    }

    fn headers(&self) -> HeaderMap {
        let mut fields = self.fields.clone();
        fields.extend([
            (header::LAST_MODIFIED, HeaderValue::from_static("Wed, 23 Dec 2026 20:47:01 GMT")),
            (header::ETAG, HeaderValue::from_static("\"archive\"")),
            (header::CONTENT_LENGTH, HeaderValue::from(self.body.len())),
        ]);
        fields
    }

    fn download(&self, split: usize, fault: Option<Fault>) -> SdkBody {
        let mut tail = self.body.clone();
        let (first, rest) = match fault {
            Some(Fault::BodyCut) => (tail.split_to(tail.len().saturating_sub(1)), Err(io::Error::from(ErrorKind::ConnectionReset))),
            _ => (tail.split_to(split.min(tail.len())), Ok(Frame::data(tail))),
        };
        let frames = stream::iter([Ok(Frame::data(first))]).chain(stream::once(async move {
            yield_now().await;
            rest
        }));
        SdkBody::from_body_1_x(StreamBody::new(frames))
    }
}

#[derive(Debug)]
struct Bucket {
    writes: Vec<(String, Object)>,
    fault: Option<Fault>,
    split: usize,
}

impl Bucket {
    fn answer(&mut self, request: &Parts, body: Bytes) -> Option<Response<SdkBody>> {
        let path = request.uri.path();
        let held = self.writes.iter().rev().find(|(key, _)| key == path);
        match request.method {
            Method::PUT => {
                let is_blocked = held.is_some() && request.headers.get(header::IF_NONE_MATCH).is_some_and(|tag| tag == "*");
                let is_accepted = !is_blocked && !matches!(self.fault, Some(Fault::WriteLost | Fault::WriteRefused));
                is_accepted.then(|| {
                    let fields = request.headers.iter().filter(|(name, _)| **name == header::CONTENT_TYPE || name.as_str().starts_with("x-amz-meta-"));
                    self.writes.push((path.to_owned(), Object { fields: fields.map(|(name, value)| (name.clone(), value.clone())).collect(), body }));
                });
                match (self.fault, is_accepted) {
                    (Some(Fault::WriteLost | Fault::RepliesLost), _) | (Some(Fault::RetryRefused), true) => None,
                    (Some(Fault::WriteRefused | Fault::RetryRefused), _) => Some(refusal(StatusCode::FORBIDDEN, "AccessDenied")),
                    (_, false) => Some(refusal(StatusCode::PRECONDITION_FAILED, "PreconditionFailed")),
                    (_, true) => Some(reply(StatusCode::OK, HeaderMap::new(), SdkBody::empty())),
                }
            }
            Method::HEAD | Method::GET => Some(match (self.fault, held) {
                (Some(Fault::ReadRefused), _) => refusal(StatusCode::FORBIDDEN, "AccessDenied"),
                (Some(Fault::BucketMissing), _) => refusal(StatusCode::NOT_FOUND, "NoSuchBucket"),
                (_, None) => refusal(StatusCode::NOT_FOUND, "NoSuchKey"),
                (fault, Some((_, object))) => {
                    let content = if request.method == Method::GET { object.download(self.split, fault) } else { SdkBody::empty() };
                    reply(StatusCode::OK, object.headers(), content)
                }
            }),
            _ => Some(refusal(StatusCode::NOT_IMPLEMENTED, "NotImplemented")),
        }
    }
}

struct Store {
    bucket: Arc<Mutex<Bucket>>,
    file: NamedTempFile,
    repository: Repository<Value>,
    _serving: JoinSet<io::Result<()>>,
}

impl Store {
    async fn serving(body: &Bytes, held: Option<&Object>) -> io::Result<Self> {
        let file = NamedTempFile::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        fs_err::write(file.path(), body)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let key = AccessKey { id: "s3-peer", secret: "s3-peer-fixture", session_token: None };
        let storage = ObjectStorage::compatible(&format!("http://{}", listener.local_addr()?), "us-west-2", key, AddressingStyle::Path);
        let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
        let bucket = Arc::new(Mutex::new(Bucket { writes: archives(held), fault: None, split: BLOCK }));
        let mut serving = JoinSet::new();
        serving.spawn(serve(listener, Arc::clone(&bucket)));
        Ok(Self { bucket, file, repository: Repository::new(storage, "backups".into(), "production/".into(), format), _serving: serving })
    }

    async fn save(&self, fault: Option<Fault>) -> Result<Archive, RepositoryError> {
        self.bucket.lock().fault = fault;
        self.repository.save(&orders(), ID, &source(), self.file.path()).await
    }

    #[track_caller]
    fn assert_archives(&self, expected: Option<&Object>) {
        let bucket = self.bucket.lock();
        assert_eq!(bucket.writes, archives(expected), "accepted writes under {:?}", bucket.fault);
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn serve(listener: TcpListener, bucket: Arc<Mutex<Bucket>>) -> io::Result<()> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(ended) = connections.join_next() => ended.map(drop)?,
            accepted = listener.accept() => {
                let bucket = Arc::clone(&bucket);
                let peer = service_fn(move |request: Request<Incoming>| {
                    let bucket = Arc::clone(&bucket);
                    async move {
                        let (head, body) = request.into_parts();
                        let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
                        bucket.lock().answer(&head, body).ok_or_else(|| io::Error::from(ErrorKind::ConnectionReset))
                    }
                });
                connections.spawn(http1::Builder::new().serve_connection(TokioIo::new(accepted?.0), peer));
            }
        }
    }
}

fn reply(status: StatusCode, fields: HeaderMap, body: SdkBody) -> Response<SdkBody> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = fields;
    response
}

fn refusal(status: StatusCode, code: &str) -> Response<SdkBody> { reply(status, HeaderMap::new(), SdkBody::from(format!("<Error><Code>{code}</Code></Error>"))) }

fn orders() -> Subject { Subject { service: "postgres".into(), name: "orders".into() } }

fn key(service: &str) -> String { format!("production/{service}/{}/{ID}", hex::encode(orders().name)) }

fn path(service: &str) -> String { format!("/backups/{}", key(service)) }

fn source() -> Value { json!({"host": "primary", "port": 5432}) }

fn content(length: usize) -> Bytes { (1_u32..).flat_map(u32::to_le_bytes).take(length).collect() }

fn tar(body: Bytes) -> Object { Object { fields: HeaderMap::new(), body }.with(header::CONTENT_TYPE, "application/x-tar") }

fn stored(body: Bytes) -> Object { tar(body).with(SOURCE, r#"{"host":"primary","port":5432}"#) }

fn archives(held: Option<&Object>) -> Vec<(String, Object)> {
    let sibling = (path("mysql"), stored(Bytes::from_static(b"other database")));
    iter::once(sibling).chain(held.map(|object| (path("postgres"), object.clone()))).collect()
}

fn changed(index: usize) -> Object { stored(content(LENGTH).iter().enumerate().map(|(at, byte)| byte ^ u8::from(at == index)).collect()) }

fn archive(length: usize) -> Result<Archive, Box<dyn Error>> { Ok(Archive { subject: orders(), id: ID, stored: "2026-12-23T20:47:01Z".parse()?, bytes: length.try_into()? }) }

fn unconfirmed(upload: &StorageError, expected: Option<&str>) -> bool {
    matches!(upload, StorageError::Unconfirmed { request, code, .. } if request.operation == "upload" && request.subject == key("postgres") && code.as_deref() == expected)
}

#[track_caller]
fn assert_unreadable<E: Error + 'static>(result: Result<Archive, RepositoryError>, cause: impl Fn(&E) -> bool) {
    let is_caused = |source: &(dyn Error + 'static)| iter::successors(Some(source), |&error| error.source()).filter_map(<dyn Error>::downcast_ref::<E>).any(cause);
    assert_matches!(
        result, Err(RepositoryError::Recovery { upload, source }) if unconfirmed(&upload, Some("PreconditionFailed")) && is_caused(&*source),
        "expected failed create and {} for {}", core::any::type_name::<E>(), key("postgres")
    );
}

#[track_caller]
fn assert_conflict(result: Result<Archive, RepositoryError>, held: &Object) {
    assert_matches!(result, Err(RepositoryError::Conflict { subject, id }) if (&subject, id) == (&orders(), ID), "{held:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::empty(0)]
#[case::one_byte(1)]
#[case::partial_final_block(LENGTH)]
#[case::every_reply_lost(LENGTH, Fault::RepliesLost)]
#[case::retry_refused_after_a_lost_reply(LENGTH, Fault::RetryRefused)]
#[tokio::test]
async fn a_free_key_accepts_one_copy_and_reopens_the_saved_bytes(#[case] length: usize, #[case(opt)] fault: Option<Fault>) -> Result<(), Box<dyn Error>> {
    let object = stored(content(length));
    let store = Store::serving(&object.body, None).await?;
    let expected = archive(length)?;
    assert_eq!(store.save(fault).await?, expected, "{length} bytes under {fault:?}");
    store.assert_archives(Some(&object));
    assert_eq!(store.save(None).await?, expected, "retry of {length} bytes under {fault:?}");
    store.assert_archives(Some(&object));
    let download = NamedTempFile::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let metadata = store.repository.open(&orders(), ID, download.reopen()?).await?;
    assert_eq!((metadata, fs_err::read(download.path())?), (source(), object.body.to_vec()), "{length} bytes under {fault:?}");
    Ok(())
}

#[rstest]
#[case::first_byte(changed(0))]
#[case::before_block_boundary(changed(BLOCK - 1))]
#[case::after_block_boundary(changed(BLOCK))]
#[case::last_byte(changed(LENGTH - 1))]
#[case::one_byte_fewer(stored(content(LENGTH - 1)))]
#[case::one_byte_more(stored(content(LENGTH + 1)))]
#[case::missing_source(tar(content(LENGTH)))]
#[case::another_host(stored(content(LENGTH)).with(SOURCE, r#"{"host":"replica","port":5432}"#))]
#[case::another_content_type(stored(content(LENGTH)).with(header::CONTENT_TYPE, "application/zip"))]
#[case::last_byte_with_every_reply_lost(changed(LENGTH - 1), Fault::RepliesLost)]
#[tokio::test]
async fn a_conflict_keeps_the_original_archive_on_every_attempt(#[case] held: Object, #[case(opt)] fault: Option<Fault>) -> Result<(), Box<dyn Error>> {
    let store = Store::serving(&content(LENGTH), Some(&held)).await?;
    for split in [1, BLOCK + 1] {
        store.bucket.lock().split = split;
        assert_conflict(store.save(fault).await, &held);
        store.assert_archives(Some(&held));
    }
    Ok(())
}

#[rstest]
#[case::read_refused(Fault::ReadRefused, "AccessDenied")]
#[case::another_404(Fault::BucketMissing, "NoSuchBucket")]
#[tokio::test]
async fn a_retry_after_a_failed_read_accepts_reordered_metadata(#[case] fault: Fault, #[case] code: &str) -> Result<(), Box<dyn Error>> {
    let held = stored(content(LENGTH)).with(SOURCE, r#"{"port":5432,"host":"primary"}"#);
    let store = Store::serving(&held.body, Some(&held)).await?;
    assert_unreadable(store.save(Some(fault)).await, |error: &GetObjectError| error.code() == Some(code));
    store.assert_archives(Some(&held));
    assert_eq!(store.save(None).await?, archive(LENGTH)?, "after {fault:?}");
    store.assert_archives(Some(&held));
    Ok(())
}

#[tokio::test]
async fn an_interrupted_matching_prefix_cannot_hide_a_conflicting_final_byte() -> Result<(), Box<dyn Error>> {
    let held = changed(LENGTH - 1);
    let store = Store::serving(&content(LENGTH), Some(&held)).await?;
    assert_unreadable(store.save(Some(Fault::BodyCut)).await, |error: &io::Error| error.kind() == ErrorKind::UnexpectedEof);
    store.assert_archives(Some(&held));
    assert_conflict(store.save(None).await, &held);
    store.assert_archives(Some(&held));
    Ok(())
}

#[tokio::test]
async fn an_accepted_write_needs_readable_confirmation() -> Result<(), Box<dyn Error>> {
    let object = stored(content(1));
    let store = Store::serving(&object.body, None).await?;
    assert_matches!(
        store.save(Some(Fault::ReadRefused)).await,
        Err(RepositoryError::Storage(StorageError::Rejected { request, status: Some(StatusCode::FORBIDDEN), .. })) if request.subject == key("postgres")
    );
    store.assert_archives(Some(&object));
    assert_eq!(store.save(None).await?, archive(object.body.len())?);
    store.assert_archives(Some(&object));
    Ok(())
}

#[rstest]
#[case::refused(Fault::WriteRefused, "AccessDenied")]
#[case::lost(Fault::WriteLost)]
#[tokio::test]
async fn a_missing_key_preserves_the_upload_failure_and_permits_a_later_create(#[case] fault: Fault, #[case(opt)] code: Option<&str>) -> Result<(), Box<dyn Error>> {
    let object = stored(content(1));
    let store = Store::serving(&object.body, None).await?;
    assert_matches!(store.save(Some(fault)).await, Err(RepositoryError::Storage(upload)) if unconfirmed(&upload, code), "under {fault:?}");
    store.assert_archives(None);
    assert_eq!(store.save(None).await?, archive(object.body.len())?);
    store.assert_archives(Some(&object));
    Ok(())
}
