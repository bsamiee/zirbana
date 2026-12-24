use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, iter};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::operation::get_object::GetObjectError;
use futures::stream::{self, BoxStream, StreamExt};
use hmac_sha256::Hash;
use http::request::Parts;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::net::TcpListener;
use tokio::task::{JoinSet, yield_now};
use uuid::{Uuid, uuid};
use zirbana_backup::{Archive, ArchiveFormat, Repository, RepositoryError, Subject};
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};

// --- [VALUES] --------------------------------------------------------------------------

const ID: Uuid = uuid!("0198c0de-5a1e-7c3b-9d42-6f1e2a3b4c5d");
const KEY: &str = "/backups/production/postgres/6f7264657273/0198c0de-5a1e-7c3b-9d42-6f1e2a3b4c5d";

// --- [TYPES] ---------------------------------------------------------------------------

type Reply = Response<StreamBody<BoxStream<'static, io::Result<Frame<Bytes>>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    WriteRefused,
    ReplyLost,
    ReadRefused,
    BodyCut,
}

#[derive(Clone, PartialEq, Eq, derive_more::Debug)]
struct Object {
    fields: BTreeMap<String, String>,
    write: u8,
    #[debug("{} bytes with SHA-256 {}", body.len(), hex::encode(Hash::hash(body)))]
    body: Bytes,
}

#[derive(Debug, Default)]
struct Bucket {
    writes: u8,
    objects: BTreeMap<String, Object>,
    fault: Option<Fault>,
}

impl Bucket {
    fn holding(object: Object) -> Self { Self { writes: object.write, objects: BTreeMap::from([(KEY.to_owned(), object)]), fault: None } }

    fn answer(&mut self, head: &Parts, body: Bytes) -> io::Result<Reply> {
        let key = head.uri.path();
        match head.method {
            Method::PUT => self.put(key, &head.headers, body),
            Method::HEAD | Method::GET => self.read(key, &head.method),
            _ => refusal(StatusCode::NOT_IMPLEMENTED, "NotImplemented"),
        }
    }

    fn put(&mut self, key: &str, headers: &HeaderMap, body: Bytes) -> io::Result<Reply> {
        let create_only = headers.get(header::IF_NONE_MATCH).is_some_and(|tag| tag == "*");
        match (self.fault, create_only && self.objects.contains_key(key)) {
            (Some(Fault::WriteRefused), _) => refusal(StatusCode::FORBIDDEN, "AccessDenied"),
            (_, true) => refusal(StatusCode::PRECONDITION_FAILED, "PreconditionFailed"),
            (fault, false) => {
                let kept = headers.iter().filter(|(name, _)| **name == header::CONTENT_TYPE || name.as_str().starts_with("x-amz-meta-"));
                let fields = kept.map(|(name, value)| Ok((name.to_string(), value.to_str().map_err(io::Error::other)?.to_owned()))).collect::<io::Result<_>>()?;
                self.writes += 1;
                self.objects.insert(key.to_owned(), Object { fields, write: self.writes, body });
                match fault {
                    Some(Fault::ReplyLost) => Err(ErrorKind::ConnectionReset.into()),
                    _ => reply(Response::builder().header(header::ETAG, format!("\"{}\"", self.writes)), stream::empty().boxed()),
                }
            }
        }
    }

    fn read(&self, key: &str, method: &Method) -> io::Result<Reply> {
        match (self.fault, self.objects.get(key)) {
            (Some(Fault::ReadRefused), _) => refusal(StatusCode::FORBIDDEN, "AccessDenied"),
            (_, None) => refusal(StatusCode::NOT_FOUND, "NoSuchKey"),
            (fault, Some(Object { fields, write, body })) => {
                let head = Response::builder()
                    .header(header::LAST_MODIFIED, format!("Wed, 23 Dec 2026 20:47:{write:02} GMT"))
                    .header(header::ETAG, format!("\"{write}\""))
                    .header(header::CONTENT_LENGTH, body.len());
                let head = fields.iter().fold(head, |head, (name, value)| head.header(name, value));
                let content = match (method, fault) {
                    (&Method::GET, Some(Fault::BodyCut)) => {
                        let received = stream::iter([Ok(Frame::data(body.slice(..body.len() / 2)))]);
                        let closed = async {
                            yield_now().await;
                            Err(ErrorKind::ConnectionReset.into())
                        };
                        received.chain(stream::once(closed)).boxed()
                    }
                    (&Method::GET, _) => stream::iter([Ok(Frame::data(body.clone()))]).boxed(),
                    _ => stream::empty().boxed(),
                };
                reply(head, content)
            }
        }
    }
}

struct Store {
    bucket: Arc<Mutex<Bucket>>,
    repository: Repository<String>,
    _serving: JoinSet<io::Result<()>>,
}

impl Store {
    async fn serving(bucket: Bucket) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let key = AccessKey { id: "s3-peer", secret: "s3-peer-fixture", session_token: None };
        let storage = ObjectStorage::compatible(&format!("http://{}", listener.local_addr()?), "us-west-2", key, AddressingStyle::Path);
        let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
        let bucket = Arc::new(Mutex::new(bucket));
        let mut serving = JoinSet::new();
        serving.spawn(accepted(listener, Arc::clone(&bucket)));
        Ok(Self { bucket, repository: Repository::new(storage, "backups".into(), "production/".into(), format), _serving: serving })
    }

    async fn save(&self, file: &NamedTempFile) -> Result<Archive, RepositoryError> { self.repository.save(&orders(), ID, &"primary".to_owned(), file.path()).await }

    fn objects(&self) -> BTreeMap<String, Object> { self.bucket.lock().objects.clone() }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn refusal(status: StatusCode, code: &str) -> io::Result<Reply> {
    let body = Bytes::from(format!("<Error><Code>{code}</Code></Error>"));
    reply(Response::builder().status(status), stream::iter([Ok(Frame::data(body))]).boxed())
}

fn reply(head: http::response::Builder, body: BoxStream<'static, io::Result<Frame<Bytes>>>) -> io::Result<Reply> { head.body(StreamBody::new(body)).map_err(io::Error::other) }

async fn accepted(listener: TcpListener, bucket: Arc<Mutex<Bucket>>) -> io::Result<()> {
    let mut connections = JoinSet::new();
    loop {
        let (stream, _) = listener.accept().await?;
        let bucket = Arc::clone(&bucket);
        connections.spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service_fn(move |request| answered(Arc::clone(&bucket), request))));
    }
}

async fn answered(bucket: Arc<Mutex<Bucket>>, request: Request<Incoming>) -> io::Result<Reply> {
    let (head, body) = request.into_parts();
    let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
    bucket.lock().answer(&head, body)
}

fn orders() -> Subject { Subject { service: "postgres".into(), name: "orders".into() } }

fn content(length: usize) -> Bytes { (0_u32..).flat_map(u32::to_le_bytes).take(length).collect() }

fn stored(body: Bytes) -> Object {
    let fields = [("content-type", "application/x-tar"), ("x-amz-meta-source", "\"primary\"")];
    Object { fields: fields.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), write: 1, body }
}

fn field(name: &str, value: &str, object: Object) -> Object { Object { fields: object.fields.into_iter().chain([(name.to_owned(), value.to_owned())]).collect(), ..object } }

fn flipped(index: usize, object: Object) -> Object { Object { body: object.body.iter().enumerate().map(|(at, byte)| byte ^ u8::from(at == index)).collect(), ..object } }

fn local(body: &Bytes) -> io::Result<NamedTempFile> {
    let file = NamedTempFile::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::write(file.path(), body)?;
    Ok(file)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_free_key_takes_the_archive_once_and_repeating_the_save_returns_it(
    #[values(None, Some(Fault::ReplyLost))] fault: Option<Fault>,
    #[values(0, 1, 200_000)] length: usize,
) -> Result<(), Box<dyn Error>> {
    let body = content(length);
    let file = local(&body)?;
    let store = Store::serving(Bucket { fault, ..Bucket::default() }).await?;
    let saved = [store.save(&file).await?, store.save(&file).await?];
    let archive = Archive { subject: orders(), id: ID, stored: "2026-12-23T20:47:01Z".parse()?, bytes: length.try_into()? };
    assert_eq!(saved, [archive.clone(), archive], "{length} bytes under {fault:?}");
    assert_eq!(store.objects(), BTreeMap::from([(KEY.to_owned(), stored(body))]), "{length} bytes under {fault:?}");
    Ok(())
}

#[rstest]
#[case::first_byte(|object| flipped(0, object))]
#[case::middle_byte(|object| flipped(100_001, object))]
#[case::last_byte(|object| flipped(199_999, object))]
#[case::one_byte_fewer(|object| Object { body: content(199_999), ..object })]
#[case::one_byte_more(|object| Object { body: content(200_001), ..object })]
#[case::another_source(|object| field("x-amz-meta-source", "\"replica\"", object))]
#[case::another_content_type(|object| field("content-type", "application/zip", object))]
#[tokio::test]
async fn a_key_holding_anything_else_is_a_conflict_and_keeps_its_object(#[case] change: fn(Object) -> Object) -> Result<(), Box<dyn Error>> {
    let body = content(200_000);
    let file = local(&body)?;
    let store = Store::serving(Bucket::holding(change(stored(body)))).await?;
    let held = store.objects();
    assert_matches!(store.save(&file).await, Err(RepositoryError::Conflict { subject, id }) if (&subject, id) == (&orders(), ID), "{held:?}");
    assert_eq!(store.objects(), held);
    Ok(())
}

#[rstest]
#[case::read_refused(Fault::ReadRefused, |cause: &(dyn Error + 'static)| cause.downcast_ref::<GetObjectError>().and_then(ProvideErrorMetadata::code) == Some("AccessDenied"))]
#[case::body_cut_halfway(Fault::BodyCut, |cause: &(dyn Error + 'static)| cause.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == ErrorKind::UnexpectedEof))]
#[tokio::test]
async fn an_unread_object_keeps_both_failures_until_a_later_save_reads_it(#[case] fault: Fault, #[case] interrupted: fn(&(dyn Error + 'static)) -> bool) -> Result<(), Box<dyn Error>> {
    let body = content(200_000);
    let file = local(&body)?;
    let store = Store::serving(Bucket { fault: Some(fault), ..Bucket::holding(stored(body)) }).await?;
    let held = store.objects();
    assert_matches!(
        store.save(&file).await,
        Err(RepositoryError::Recovery { upload, source })
            if upload.code() == Some("PreconditionFailed") && iter::successors(Some(&*source as &(dyn Error + 'static)), |&cause| cause.source()).any(interrupted),
        "{fault:?}"
    );
    store.bucket.lock().fault = None;
    let archive = Archive { subject: orders(), id: ID, stored: "2026-12-23T20:47:01Z".parse()?, bytes: 200_000 };
    assert_eq!((store.save(&file).await?, store.objects()), (archive, held), "after {fault:?}");
    Ok(())
}

#[tokio::test]
async fn a_refused_write_to_a_free_key_returns_the_refusal() -> Result<(), Box<dyn Error>> {
    let file = local(&content(200_000))?;
    let store = Store::serving(Bucket { fault: Some(Fault::WriteRefused), ..Bucket::default() }).await?;
    assert_matches!(store.save(&file).await, Err(RepositoryError::Storage(refused)) if refused.code() == Some("AccessDenied"));
    assert_eq!(store.objects(), BTreeMap::new());
    Ok(())
}
