use core::{assert_matches, num::NonZero};
use std::sync::{Arc, OnceLock};

use aws_sdk_s3::Client;
use aws_sdk_s3::config::interceptors::AfterDeserializationInterceptorContextRef;
use aws_sdk_s3::config::{ConfigBag, Intercept, RequestChecksumCalculation, ResponseChecksumValidation, RuntimeComponents};
use aws_sdk_s3::error::BoxError;
use aws_sdk_s3::operation::put_object::PutObjectOutput;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Tag, Tagging};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use http::{Method, StatusCode, header};
use rstest::rstest;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_docker_tests::{Store, store};
use zirbana_object_storage::tenants::{Engine, Server};
use zirbana_object_storage::{BucketError, Enforcement, ObjectProperty, RestoreCondition, RestoreConditions};

use crate::{Failure, config, intact};

// --- [FIXTURES] ------------------------------------------------------------------------

const MULTIPART: usize = 20 * 1024 * 1024;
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

#[derive(Debug)]
struct LostUploadReply;

impl Intercept for LostUploadReply {
    fn name(&self) -> &'static str { stringify!(LostUploadReply) }

    fn read_after_deserialization(&self, context: &AfterDeserializationInterceptorContextRef<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        match context.output_or_error().ok().and_then(|output| output.downcast_ref::<PutObjectOutput>()) {
            Some(_) => Err("lost reply after storing the object".into()),
            None => Ok(()),
        }
    }
}

async fn bucket_on(engine: Engine, kind: Store) -> Result<(Server, String), Failure> {
    let [id, secret, bucket] = core::array::from_fn(|_| Uuid::new_v4().simple().to_string());
    let endpoint = store(kind, &id, &secret)?;
    let settings = config(&endpoint, &id, &secret, &intact())
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    let server = Server::new(engine, &settings);
    server.storage().s3().create_bucket().bucket(&bucket).send().await?;
    Ok((server, bucket))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Store::Seaweedfs)]
#[case::rustfs(Engine::Rustfs, Store::Rustfs)]
#[tokio::test]
async fn a_write_after_the_last_read_survives_the_restore(#[case] engine: Engine, #[case] kind: Store) -> Result<(), Failure> {
    let (server, source) = bucket_on(engine, kind).await?;
    let storage = server.storage();
    let s3 = storage.s3();
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let transport = s3.config().http_client().ok_or("the object server needs an HTTP transport")?;
    let contest = async |method: Method, expected: RestoreCondition, select: fn(&RestoreConditions) -> Option<RestoreCondition>| -> Result<(), Failure> {
        let bucket = Uuid::new_v4().simple().to_string();
        s3.create_bucket().bucket(&bucket).send().await?;
        let etag = match expected {
            RestoreCondition::AbsentKey { .. } => None,
            RestoreCondition::ReviewedEtag { .. } => {
                let reviewed = s3.put_object().bucket(&bucket).key(KEY).body(ByteStream::from_static(b"reviewed")).send().await?;
                Some(Arc::<str>::from(reviewed.e_tag().ok_or("the reviewed object has no ETag")?))
            }
        };
        let plan = storage.plan_bucket_restore(&bucket, archive.path(), bound).await?;
        assert_eq!(select(plan.conditions()), Some(expected), "{engine:?} {method} review");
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
        let result = contested.restore_bucket(&bucket, archive.path(), &plan, bound).await;
        let current = s3.get_object().bucket(&bucket).key(KEY).send().await?.body.collect().await?.into_bytes();
        assert_matches!(result, Err(BucketError::Changed(_)), "{engine:?} accepted {method} despite {expected}");
        assert_eq!(current.as_ref(), COMPETING, "{engine:?} lost the concurrent write on {method} with {expected}");
        assert_eq!(response.get(), Some(&(method, StatusCode::PRECONDITION_FAILED)), "{engine:?} must reject {expected}");
        let open = s3.list_multipart_uploads().bucket(&bucket).prefix(KEY).send().await?;
        assert_matches!(open.uploads(), [], "a refused restore must leave no unfinished upload of {bucket}/{KEY}");
        Ok(())
    };
    let absent = RestoreCondition::AbsentKey { enforcement: Enforcement::Supported };
    let matching = RestoreCondition::ReviewedEtag { enforcement: Enforcement::Supported };
    let capture = async || storage.archive_bucket(&source, archive.reopen()?, bound).await;
    capture().await?;
    contest(Method::DELETE, matching, |review| review.remove).await?;
    let put = |body| s3.put_object().bucket(&source).key(KEY).body(body).send();
    put(ByteStream::from_static(b"archived")).await?;
    capture().await?;
    contest(Method::PUT, absent, |review| review.add.map(|upload| upload.put_object)).await?;
    contest(Method::PUT, matching, |review| review.replace.map(|upload| upload.put_object)).await?;
    put(ByteStream::from(vec![7; MULTIPART])).await?;
    capture().await?;
    contest(Method::POST, absent, |review| review.add.map(|upload| upload.complete_multipart_upload)).await?;
    contest(Method::POST, matching, |review| review.replace.map(|upload| upload.complete_multipart_upload)).await
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Store::Seaweedfs)]
#[case::rustfs(Engine::Rustfs, Store::Rustfs)]
#[tokio::test]
async fn a_tag_edit_invalidates_the_review_and_a_completed_addition_drops_out_on_retry(#[case] engine: Engine, #[case] kind: Store) -> Result<(), Failure> {
    let (server, bucket) = bucket_on(engine, kind).await?;
    let storage = server.storage();
    let s3 = storage.s3();
    let put = |key: &str| s3.put_object().bucket(&bucket).key(key);
    put("caption").body(ByteStream::from_static(b"original")).send().await?;
    put("video").body(ByteStream::from(vec![7; MULTIPART])).send().await?;
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let saved = storage.archive_bucket(&bucket, archive.reopen()?, bound).await?;
    storage.delete_object(&bucket, "caption", None).await?;
    put("video").body(ByteStream::from_static(b"replacement")).send().await?;
    let extra = put("extra").body(ByteStream::from_static(b"extra")).send().await?;
    let review = || storage.plan_bucket_restore(&bucket, archive.path(), bound);
    let stale = review().await?;
    let tag = Tag::builder().key("owner").value("editor").build()?;
    let tags = Tagging::builder().tag_set(tag).build()?;
    s3.put_object_tagging().bucket(&bucket).key("extra").tagging(tags).send().await?;
    let changed = storage.restore_bucket(&bucket, archive.path(), &stale, bound).await;
    let held = s3.head_object().bucket(&bucket).key("extra").send().await?;
    let etag = extra.e_tag().ok_or("the uploaded object has no ETag")?;
    assert_matches!(
        changed,
        Err(BucketError::Changed(_)) if stale.conditions().etag_omissions.contains(&ObjectProperty::Tags) && held.e_tag() == Some(etag),
        "a tag-only change with the same ETag must stop the entire restore"
    );
    assert_matches!(storage.head_object(&bucket, "caption", None).await?, None, "a stale removal allowed an addition");
    let reviewed = review().await?;
    let interrupted = storage.configured(|builder| builder.interceptor(LostUploadReply)).restore_bucket(&bucket, archive.path(), &reviewed, bound).await;
    assert_matches!(interrupted, Err(BucketError::Transfer(error)) if !error.is_rejected(), "the server accepted the addition before the reply was lost");
    let remaining = review().await?;
    reviewed.covers(&remaining)?;
    assert_matches!((reviewed.conditions().add, remaining.conditions().add), (Some(_), None), "the restored caption no longer needs an absent key");
    let restored = storage.restore_bucket(&bucket, archive.path(), &reviewed, bound).await?;
    assert_eq!(restored, saved, "the multipart replacement and the remaining removal must finish");
    assert_eq!(storage.restore_bucket(&bucket, archive.path(), &reviewed, bound).await?, saved, "a fully completed restore can be retried");
    Ok(())
}
