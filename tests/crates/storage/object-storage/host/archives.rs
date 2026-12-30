use core::future::{pending, ready};
use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, num::NonZero};
use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, OnceLock};

use aws_sdk_s3::Client;
use aws_sdk_s3::config::interceptors::AfterDeserializationInterceptorContextRef;
use aws_sdk_s3::config::{ConfigBag, Intercept, RuntimeComponents};
use aws_sdk_s3::error::BoxError;
use aws_sdk_s3::operation::put_object::PutObjectOutput;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketVersioningStatus, Tag, Tagging, VersioningConfiguration};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use http::{Method, StatusCode, header};
use rstest::rstest;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_docker_tests::Service;
use zirbana_object_storage::servers::Engine;
use zirbana_object_storage::{BucketError, Enforcement, ObjectProperty, RestoreConditions};

use super::{Failure, MULTIPART, bucket_on};

// --- [FIXTURES] ------------------------------------------------------------------------

const KEY: &str = "row";
const COMPETING: &[u8] = b"another writer";

#[derive(Debug)]
struct ConcurrentWriter {
    upstream: SharedHttpConnector,
    writer: Client,
    bucket: Arc<str>,
    etag: Option<Arc<str>>,
    response: Arc<OnceLock<(Method, StatusCode)>>,
}

impl HttpConnector for ConcurrentWriter {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let headers = request.headers();
        let condition = (headers.get(header::IF_MATCH), headers.get(header::IF_NONE_MATCH));
        let expected = match self.etag.as_deref() {
            Some(etag) => (Some(etag), None),
            None => (None, Some("*")),
        };
        let method = match (request.method().parse(), request.uri().contains("uploadId=")) {
            (Ok(method @ (Method::PUT | Method::DELETE)), false) | (Ok(method @ Method::POST), true) if condition == expected => method,
            _ => return self.upstream.call(request),
        };
        let write = self.writer.put_object().bucket(self.bucket.as_ref()).key(KEY).body(ByteStream::from_static(COMPETING));
        let (upstream, response) = (self.upstream.clone(), Arc::clone(&self.response));
        HttpConnectorFuture::new(async move {
            write.send().await.map_err(|source| ConnectorError::user(source.into()))?;
            let answer = upstream.call(request).await?;
            response.get_or_init(|| (method, answer.status().into()));
            Ok(answer)
        })
    }
}

#[derive(Debug, Default)]
struct LostConnection(AtomicBool);

impl Intercept for LostConnection {
    fn name(&self) -> &'static str { stringify!(LostConnection) }

    fn read_after_deserialization(&self, context: &AfterDeserializationInterceptorContextRef<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        let is_stored = context.output_or_error().is_ok_and(|output| output.downcast_ref::<PutObjectOutput>().is_some());
        let is_lost = self.0.fetch_or(is_stored, Ordering::Relaxed) || is_stored;
        (!is_lost).ok_or_else(|| "the connection was lost once the object was stored".into())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_write_after_the_last_read_survives_the_restore(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (server, source) = bucket_on(engine, start).await?;
    let storage = server.storage();
    let s3 = storage.s3();
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let transport = s3.config().http_client().ok_or("the object server needs an HTTP transport")?;
    let contest = async |method: Method, reviewed: Option<&'static [u8]>, select: fn(&RestoreConditions) -> Option<Enforcement>| -> Result<(), Failure> {
        let bucket = Uuid::new_v4().simple().to_string();
        s3.create_bucket().bucket(&bucket).send().await?;
        let etag = match reviewed {
            Some(contents) => {
                let object = s3.put_object().bucket(&bucket).key(KEY).body(ByteStream::from_static(contents)).send().await?;
                Some(Arc::<str>::from(object.e_tag().ok_or("the reviewed object has no ETag")?))
            }
            None => None,
        };
        let plan = storage.stage_bucket(&bucket, archive.path(), bound).await?;
        assert_eq!(select(plan.conditions()), Some(Enforcement::Supported), "{engine:?} {method} review");
        let response = Arc::new(OnceLock::new());
        let recorded = Arc::clone(&response);
        let writer = s3.clone();
        let transport = transport.clone();
        let target = Arc::<str>::from(bucket.as_str());
        let client = http_client_fn(move |settings, components| {
            SharedHttpConnector::new(ConcurrentWriter {
                upstream: transport.http_connector(settings, components),
                writer: writer.clone(),
                bucket: Arc::clone(&target),
                etag: etag.clone(),
                response: Arc::clone(&recorded),
            })
        });
        let contested = storage.configured(|builder| builder.http_client(client));
        let result = contested.install_bucket(archive.path(), &plan, bound).await;
        let current = s3.get_object().bucket(&bucket).key(KEY).send().await?.body.collect().await?.into_bytes();
        assert_matches!(result, Err(BucketError::Changed(_)), "{engine:?} accepted {method} over another writer");
        assert_eq!(current.as_ref(), COMPETING, "{engine:?} lost the concurrent write on {method}");
        assert_eq!(response.get(), Some(&(method, StatusCode::PRECONDITION_FAILED)), "{engine:?} must reject the condition");
        let open = s3.list_multipart_uploads().bucket(&bucket).prefix(KEY).send().await?;
        assert_matches!(open.uploads(), [], "a refused restore must leave no unfinished upload of {bucket}/{KEY}");
        Ok(())
    };
    let reviewed = Some(&b"reviewed"[..]);
    let capture = async || storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?, bound).await?.complete();
    capture().await?;
    contest(Method::DELETE, reviewed, |review| review.remove).await?;
    let put = |body| s3.put_object().bucket(&source).key(KEY).body(body).send();
    put(ByteStream::from_static(b"archived")).await?;
    capture().await?;
    contest(Method::PUT, None, |review| review.add).await?;
    contest(Method::PUT, reviewed, |review| review.replace).await?;
    put(ByteStream::from(vec![7; MULTIPART])).await?;
    capture().await?;
    contest(Method::POST, None, |review| review.add).await?;
    contest(Method::POST, reviewed, |review| review.replace).await
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_tag_edit_invalidates_the_review_and_a_completed_addition_drops_out_on_retry(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (server, bucket) = bucket_on(engine, start).await?;
    let storage = server.storage();
    let s3 = storage.s3();
    let put = |key: &str| s3.put_object().bucket(&bucket).key(key);
    put("caption").body(ByteStream::from_static(b"original")).send().await?;
    put("video").body(ByteStream::from(vec![7; MULTIPART])).send().await?;
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let saved = storage.snapshot_bucket(&bucket, |_| false).await?.capture(archive.reopen()?, bound).await?.complete()?;
    storage.delete_object(&bucket, "caption", None).await?;
    put("video").body(ByteStream::from_static(b"replacement")).send().await?;
    let extra = put("extra").body(ByteStream::from_static(b"extra")).send().await?;
    let review = || storage.stage_bucket(&bucket, archive.path(), bound);
    let stale = review().await?;
    let tag = Tag::builder().key("owner").value("editor").build()?;
    let tags = Tagging::builder().tag_set(tag).build()?;
    s3.put_object_tagging().bucket(&bucket).key("extra").tagging(tags).send().await?;
    let changed = storage.install_bucket(archive.path(), &stale, bound).await;
    let tagged = s3.head_object().bucket(&bucket).key("extra").send().await?;
    let etag = extra.e_tag().ok_or("the uploaded object has no ETag")?;
    assert_matches!(
        changed,
        Err(BucketError::Changed(_)) if stale.conditions().etag_omissions.contains(&ObjectProperty::Tags) && tagged.e_tag() == Some(etag),
        "a tag-only change with the same ETag must stop the entire restore"
    );
    assert_matches!(storage.head_object(&bucket, "caption", None).await?, None, "a stale removal allowed an addition");
    let reviewed = review().await?;
    let interrupted = storage.configured(|builder| builder.interceptor(LostConnection::default())).install_bucket(archive.path(), &reviewed, bound).await;
    assert_matches!(interrupted, Err(BucketError::Transfer(error)) if !error.is_rejected(), "the server accepted the addition before the reply was lost");
    let remaining = review().await?;
    reviewed.covers(&remaining)?;
    assert_matches!((reviewed.conditions().add, remaining.conditions().add), (Some(_), None), "the restored caption no longer needs an absent key");
    let restored = storage.install_bucket(archive.path(), &reviewed, bound).await?;
    assert_eq!(restored, saved, "the multipart replacement and the remaining removal must finish");
    assert_eq!(storage.install_bucket(archive.path(), &reviewed, bound).await?, saved, "a fully completed restore can be retried");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_snapshot_of_a_versioned_bucket_keeps_what_is_replaced_or_deleted_afterwards(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (server, bucket) = bucket_on(engine, start).await?;
    let (storage, bound, archive) = (server.storage(), NonZero::<usize>::MIN, NamedTempFile::new()?);
    let s3 = storage.s3();
    let versioning = VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build();
    s3.put_bucket_versioning().bucket(&bucket).versioning_configuration(versioning).send().await?;
    let put = |key: &str, contents: &'static [u8]| s3.put_object().bucket(&bucket).key(key).body(ByteStream::from_static(contents)).send();
    put("replaced", b"before").await?;
    put("deleted", b"before").await?;
    let snapshot = storage.snapshot_bucket(&bucket, |_| false).await?;
    put("replaced", b"after").await?;
    put("added", b"after").await?;
    storage.delete_object(&bucket, "deleted", None).await?;
    let is_versioned = snapshot.is_versioned();
    snapshot.capture(archive.reopen()?, bound).await?.complete()?;

    let copy = Uuid::new_v4().simple().to_string();
    s3.create_bucket().bucket(&copy).send().await?;
    let plan = storage.stage_bucket(&copy, archive.path(), bound).await?;
    storage.install_bucket(archive.path(), &plan, bound).await?;
    for key in ["replaced", "deleted"] {
        let contents = s3.get_object().bucket(&copy).key(key).send().await?.body.collect().await?.into_bytes();
        assert_eq!(contents.as_ref(), b"before", "`{key}` as the snapshot saw it");
    }
    assert_eq!(s3.list_objects_v2().bucket(&copy).send().await?.key_count, Some(2), "an object written later is not in the copy");
    let unversioned = storage.snapshot_bucket(&copy, |_| false).await?;
    assert_eq!((is_versioned, unversioned.is_versioned()), (true, false), "whether writers may go on after the listing, in the bucket with versions and in its copy without");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_rehearsal_leaves_no_bucket_behind_however_it_ends(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    const SCRATCH: &str = "rehearsal";
    let (server, bucket) = bucket_on(engine, start).await?;
    let (storage, bound, [archive, damaged]) = (server.storage(), NonZero::<usize>::MIN, [NamedTempFile::new()?, NamedTempFile::new()?]);
    let put = |bucket: &str, key: &str| storage.s3().put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"row")).send();
    put(&bucket, KEY).await?;
    let captured = storage.snapshot_bucket(&bucket, |_| false).await?.capture(archive.reopen()?, bound).await?.complete()?;
    fs_err::write(damaged.path(), b"no archive")?;

    server.create_bucket(SCRATCH).await?;
    put(SCRATCH, "left by a killed rehearsal").await?;
    assert_eq!(server.rehearse(SCRATCH, archive.path(), bound, pending()).await?, Some(captured));
    assert_eq!(server.rehearse(SCRATCH, archive.path(), bound, ready(())).await?, None, "a rehearsal stopped at its start");
    assert_matches!(server.rehearse(SCRATCH, damaged.path(), bound, pending()).await, Err(BucketError::File(_)), "a file that is no archive");
    assert_eq!(storage.bucket_names().await?, BTreeSet::from([bucket]));
    Ok(())
}
