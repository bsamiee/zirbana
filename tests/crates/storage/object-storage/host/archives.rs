use core::future::{pending, ready};
use core::{assert_matches, num::NonZero};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketVersioningStatus, ObjectLockLegalHold, ObjectLockLegalHoldStatus, Tag, Tagging, VersioningConfiguration};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use futures::future::{BoxFuture, FutureExt};
use http::{Method, StatusCode, header};
use rstest::rstest;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, wire};
use zirbana_object_storage::servers::Engine;
use zirbana_object_storage::{BucketError, Enforcement, ObjectProperty, RestoreConditions};

use super::{Failure, MULTIPART, bucket_on, swept};

// --- [FIXTURES] ------------------------------------------------------------------------

const KEY: &str = "row";
const ONE: NonZero<usize> = NonZero::<usize>::MIN;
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

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_write_after_the_last_read_survives_the_restore(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (server, source) = bucket_on(engine).await?;
    let storage = server.storage();
    let s3 = storage.s3();
    let archive = NamedTempFile::new()?;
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
        let plan = storage.stage_bucket(&bucket, archive.path(), ONE).await?;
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
        let result = contested.install_bucket(archive.path(), &plan, ONE).await;
        let current = s3.get_object().bucket(&bucket).key(KEY).send().await?.body.collect().await?.into_bytes();
        assert_matches!(result, Err(BucketError::Changed(_)), "{engine:?} accepted {method} over another writer");
        assert_eq!(current.as_ref(), COMPETING, "{engine:?} lost the concurrent write on {method}");
        assert_eq!(response.get(), Some(&(method, StatusCode::PRECONDITION_FAILED)), "{engine:?} must reject the condition");
        let open = s3.list_multipart_uploads().bucket(&bucket).prefix(KEY).send().await?;
        assert_matches!(open.uploads(), [], "a refused restore must leave no unfinished upload of {bucket}/{KEY}");
        Ok(())
    };
    let reviewed = Some(&b"reviewed"[..]);
    let capture = async || storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?, ONE).await?.complete();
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
#[tokio::test]
async fn an_edit_that_leaves_the_etag_invalidates_a_reviewed_restore(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let ((server, source), archive, target) = (bucket_on(engine).await?, NamedTempFile::new()?, Uuid::new_v4().simple().to_string());
    let (storage, s3) = (server.storage(), server.storage().s3());
    let put = |bucket: &str, key: &str| s3.put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"original")).send();
    put(&source, "caption").await?;
    storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?, ONE).await?.complete()?;
    s3.create_bucket().bucket(&target).object_lock_enabled_for_bucket(true).send().await?;
    let extra = put(&target, "extra").await?;
    let tagging = async {
        let tags = Tagging::builder().tag_set(Tag::builder().key("owner").value("editor").build()?).build()?;
        s3.put_object_tagging().bucket(&target).key("extra").tagging(tags).send().await?;
        Ok::<_, Failure>(())
    };
    let holding = async {
        let hold = ObjectLockLegalHold::builder().status(ObjectLockLegalHoldStatus::On).build();
        s3.put_object_legal_hold().bucket(&target).key("extra").legal_hold(hold).send().await?;
        Ok::<_, Failure>(())
    };
    let edits: [(ObjectProperty, BoxFuture<'_, Result<(), Failure>>); 2] = [(ObjectProperty::Tags, tagging.boxed()), (ObjectProperty::LegalHold, holding.boxed())];
    for (property, edit) in edits {
        let stale = storage.stage_bucket(&target, archive.path(), ONE).await?;
        edit.await?;
        let changed = storage.install_bucket(archive.path(), &stale, ONE).await;
        let edited = s3.head_object().bucket(&target).key("extra").send().await?;
        assert_matches!(changed, Err(BucketError::Changed(key)) if key == "extra" && stale.conditions().etag_omissions.contains(&property) && edited.e_tag() == extra.e_tag(), "an edit of {property}");
    }
    assert_matches!(storage.head_object(&target, "caption", None).await?, None, "a stale removal allowed an addition");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_restore_cut_at_any_write_is_finished_by_its_reviewed_plan(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let ((server, source), archive) = (bucket_on(engine).await?, NamedTempFile::new()?);
    let (storage, s3) = (server.storage(), server.storage().s3());
    let put = |bucket: &str, key: &str, body: ByteStream| s3.put_object().bucket(bucket).key(key).body(body).send();
    put(&source, "caption", ByteStream::from_static(b"original")).await?;
    put(&source, "video", ByteStream::from(vec![7; MULTIPART])).await?;
    let saved = storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?, ONE).await?.complete()?;
    let transport = s3.config().http_client().ok_or("the object server needs an HTTP transport")?;
    let restoring = async |point: &Arc<Failpoint>| -> Result<(), Failure> {
        let bucket = Uuid::new_v4().simple().to_string();
        s3.create_bucket().bucket(&bucket).send().await?;
        put(&bucket, "video", ByteStream::from_static(b"replacement")).await?;
        put(&bucket, "extra", ByteStream::from_static(b"extra")).await?;
        let plan = storage.stage_bucket(&bucket, archive.path(), ONE).await?;
        let interrupted = storage.configured(|config| config.http_client(wire::sdk(transport.clone(), point)));
        let ended = point.run(Box::pin(interrupted.install_bucket(archive.path(), &plan, ONE))).await;
        for run in ["the next run", "a further run"] {
            let restored = Box::pin(storage.install_bucket(archive.path(), &plan, ONE)).await.map_err(|failure| format!("{failure:?} in {run} after {ended:?}"))?;
            assert_eq!(restored, saved, "{run} after {ended:?}");
        }
        Ok(())
    };
    swept(Fault::LostReply, 2, &restoring).await?;
    swept(Fault::CrashAfter, 2, &restoring).await
}

#[rstest]
#[tokio::test]
async fn a_snapshot_holds_what_it_listed_or_names_what_is_gone(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let ((server, bucket), archive) = (bucket_on(engine).await?, NamedTempFile::new()?);
    let (storage, s3) = (server.storage(), server.storage().s3());
    let versioning = VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build();
    s3.put_bucket_versioning().bucket(&bucket).versioning_configuration(versioning).send().await?;
    let put = |key: &str, contents: &'static [u8]| s3.put_object().bucket(&bucket).key(key).body(ByteStream::from_static(contents)).send();
    for key in ["replaced", "deleted", "omitted"] {
        put(key, b"before").await?;
    }
    let snapshot = storage.snapshot_bucket(&bucket, |key| key == b"omitted").await?;
    put("replaced", b"after").await?;
    put("added", b"after").await?;
    storage.delete_object(&bucket, "deleted", None).await?;
    let is_versioned = snapshot.is_versioned();
    snapshot.capture(archive.reopen()?, ONE).await?.complete()?;

    let copy = Uuid::new_v4().simple().to_string();
    s3.create_bucket().bucket(&copy).send().await?;
    let plan = storage.stage_bucket(&copy, archive.path(), ONE).await?;
    storage.install_bucket(archive.path(), &plan, ONE).await?;
    for key in ["replaced", "deleted"] {
        let contents = s3.get_object().bucket(&copy).key(key).send().await?.body.collect().await?.into_bytes();
        assert_eq!(contents.as_ref(), b"before", "`{key}` as the snapshot saw it");
    }
    assert_eq!(s3.list_objects_v2().bucket(&copy).send().await?.key_count, Some(2), "neither the omitted object nor one written later is in the copy");

    let unversioned = storage.snapshot_bucket(&copy, |_| false).await?;
    assert_eq!((is_versioned, unversioned.is_versioned()), (true, false), "whether writers may go on after the listing, in the bucket with versions and in its copy without");
    storage.delete_object(&copy, "deleted", None).await?;
    let partial = unversioned.capture(tempfile::tempfile()?, ONE).await?;
    assert_eq!((partial.archive.objects, partial.changed.as_slice()), (1, ["deleted".to_owned()].as_slice()), "an object that went before it was read");
    assert_matches!(partial.complete(), Err(BucketError::Changed(_)), "a copy that has to be whole");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_rehearsal_leaves_no_bucket_behind_however_it_ends(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    const SCRATCH: &str = "rehearsal";
    let (server, bucket) = bucket_on(engine).await?;
    let (storage, [archive, damaged]) = (server.storage(), [NamedTempFile::new()?, NamedTempFile::new()?]);
    let put = |bucket: &str, key: &str| storage.s3().put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"row")).send();
    put(&bucket, KEY).await?;
    let captured = storage.snapshot_bucket(&bucket, |_| false).await?.capture(archive.reopen()?, ONE).await?.complete()?;
    fs_err::write(damaged.path(), b"no archive")?;

    server.create_bucket(SCRATCH).await?;
    put(SCRATCH, "left by a killed rehearsal").await?;
    assert_eq!(server.rehearse(SCRATCH, archive.path(), ONE, pending()).await?, Some(captured));
    assert_eq!(server.rehearse(SCRATCH, archive.path(), ONE, ready(())).await?, None, "a rehearsal stopped at its start");
    assert_matches!(server.rehearse(SCRATCH, damaged.path(), ONE, pending()).await, Err(BucketError::File(_)), "a file that is no archive");
    assert_eq!(storage.bucket_names().await?, BTreeSet::from([bucket]));
    Ok(())
}
