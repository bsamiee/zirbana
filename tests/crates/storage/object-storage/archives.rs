use core::{
    assert_matches,
    num::NonZero,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, SharedCredentialsProvider};
use aws_sdk_s3::primitives::SdkBody;
use aws_sdk_s3::types::ObjectLockLegalHoldStatus;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_types::SdkConfig;
use http::{StatusCode, header};
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::Provider;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_object_storage::buckets::Enforcement;
use zirbana_object_storage::tenants::{Engine, Server};
use zirbana_object_storage::transfers::{Upload, Uploaded};
use zirbana_object_storage::{BucketArchive, BucketChanges, BucketError, ObjectProperty, ObjectStorage, RestoreConditions};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Objects {
    writes: Arc<AtomicUsize>,
    author: &'static str,
    hold: Option<ObjectLockLegalHoldStatus>,
    rejection: Option<(StatusCode, &'static str)>,
    missing_at_download: bool,
}

impl HttpConnector for Objects {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (status, body) = match request.method() {
            "GET" if request.uri().contains("versioning") => (StatusCode::OK, "<VersioningConfiguration/>"),
            "GET" if request.uri().contains("tagging") => (StatusCode::OK, "<Tagging><TagSet/></Tagging>"),
            "GET" if request.uri().contains("/empty") || self.writes.load(Ordering::Relaxed) > 0 => (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"),
            "GET" if request.uri().contains("list-type=") =>
                (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>row</Key><ETag>\"one\"</ETag></Contents></ListBucketResult>"),
            "GET" | "HEAD" if self.missing_at_download && request.headers().get(header::IF_MATCH).is_some() => (StatusCode::NOT_FOUND, ""),
            "GET" | "HEAD" => (StatusCode::OK, ""),
            _ => {
                self.writes.fetch_add(1, Ordering::Relaxed);
                match (request.method(), request.headers().get(header::IF_MATCH), request.headers().get(header::IF_NONE_MATCH)) {
                    ("DELETE", Some("\"one\""), None) | ("PUT", None, Some("*")) => self.rejection.unwrap_or((StatusCode::NO_CONTENT, "")),
                    _ => (StatusCode::BAD_REQUEST, "<Error><Code>InvalidRequest</Code></Error>"),
                }
            }
        };
        let mut reply = HttpResponse::new(status.into(), SdkBody::from(body));
        reply.headers_mut().insert(header::CONTENT_LENGTH, body.len().to_string());
        reply.headers_mut().insert(header::ETAG, "\"one\"");
        reply.headers_mut().insert(header::LAST_MODIFIED, "Sun, 06 Nov 1994 08:49:37 GMT");
        reply.headers_mut().insert("x-amz-version-id", "v1");
        reply.headers_mut().insert("x-amz-meta-author", self.author);
        self.hold.iter().for_each(|hold| {
            reply.headers_mut().insert("x-amz-object-lock-legal-hold", hold.as_str().to_owned());
        });
        HttpConnectorFuture::ready(Ok(reply))
    }
}

impl Objects {
    fn config(&self) -> SdkConfig {
        let shared = self.clone();
        SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone())))
            .region(Region::from_static("us-east-1"))
            .endpoint_url("http://store.example")
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new("id", "secret", None, None, "case")))
            .build()
    }
}

async fn archive_bucket(storage: &ObjectStorage, bucket: &str, archive: &NamedTempFile) -> Result<BucketArchive, BucketError> {
    storage.snapshot_bucket(bucket, |_| false).await?.archive(archive.reopen()?, NonZero::<usize>::MIN).await?.complete()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_reviewed_deletion_cannot_follow_a_bucket_to_another_engine() -> Result<(), BucketError> {
    let objects = Objects::default();
    let config = objects.config();
    let source = Server::new(Engine::Seaweedfs, &config);
    let target = Server::new(Engine::Rustfs, &config);
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(source.storage(), "empty", &archive).await?;
    let reviewed = source.storage().plan_bucket_restore("files", archive.path(), bound).await?;
    let result = target.storage().restore_bucket("files", archive.path(), &reviewed, bound).await;
    assert_matches!((result, objects.writes.load(Ordering::Relaxed)), (Err(BucketError::Plan), 0), "the same revisions on another engine");
    Ok(())
}

#[rstest]
#[case::user_metadata(ObjectProperty::UserMetadata, |objects| Objects { author: "editor", ..objects })]
#[case::legal_hold(ObjectProperty::LegalHold, |objects| Objects { hold: Some(ObjectLockLegalHoldStatus::On), ..objects })]
#[tokio::test]
async fn a_property_change_alone_invalidates_a_reviewed_deletion(#[case] property: ObjectProperty, #[case] edit: fn(Objects) -> Objects) -> Result<(), BucketError> {
    let objects = Objects { author: "collector", ..Objects::default() };
    let source = Server::new(Engine::Seaweedfs, &objects.config());
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(source.storage(), "empty", &archive).await?;
    let plan = source.storage().plan_bucket_restore("files", archive.path(), bound).await?;
    let edited = edit(objects);
    let target = Server::new(Engine::Seaweedfs, &edited.config());
    let result = target.storage().restore_bucket("files", archive.path(), &plan, bound).await;
    assert_matches!(
        (result, edited.writes.load(Ordering::Relaxed)),
        (Err(BucketError::Changed(_)), 0) if plan.conditions().etag_omissions.contains(&property),
        "changed {property} with the same ETag, version and time"
    );
    let fresh = target.storage().plan_bucket_restore("files", archive.path(), bound).await?;
    target.storage().restore_bucket("files", archive.path(), &fresh, bound).await?;
    assert_eq!(edited.writes.load(Ordering::Relaxed), 1, "the newly reviewed version can be hidden with one conditional deletion");
    Ok(())
}

#[tokio::test]
async fn a_lost_bucket_during_deletion_is_a_store_failure() -> Result<(), BucketError> {
    let objects = Objects { rejection: Some((StatusCode::NOT_FOUND, "<Error><Code>NoSuchBucket</Code></Error>")), ..Objects::default() };
    let server = Server::new(Engine::Seaweedfs, &objects.config());
    let storage = server.storage();
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(storage, "empty", &archive).await?;
    let plan = storage.plan_bucket_restore("files", archive.path(), bound).await?;
    let result = storage.restore_bucket("files", archive.path(), &plan, bound).await;
    assert_matches!((result, objects.writes.load(Ordering::Relaxed)), (Err(BucketError::Transfer(error)), 1) if error.status() == Some(StatusCode::NOT_FOUND), "lost destination");
    Ok(())
}

#[tokio::test]
async fn an_omitted_key_is_neither_read_nor_archived() -> Result<(), BucketError> {
    let objects = Objects { missing_at_download: true, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let archived = server.storage().snapshot_bucket("files", |key| key == b"row").await?.archive(archive.reopen()?, bound).await?.complete()?;
    let plan = server.storage().plan_bucket_restore("empty", archive.path(), bound).await?;
    assert_eq!((archived, plan.changes()), (BucketArchive { objects: 0, bytes: 0 }, BucketChanges::default()), "the only object of the bucket stays behind");
    Ok(())
}

#[tokio::test]
async fn a_key_lost_between_listing_and_download_is_named_and_left_out() -> Result<(), BucketError> {
    let objects = Objects { missing_at_download: true, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let captured = server.storage().snapshot_bucket("files", |_| false).await?.archive(tempfile::tempfile()?, NonZero::<usize>::MIN).await?;
    assert_eq!((captured.archive, captured.changed.as_slice()), (BucketArchive { objects: 0, bytes: 0 }, &["row".to_owned()][..]), "a bodyless 404 during conditional download");
    assert_matches!(captured.complete(), Err(BucketError::Changed(_)), "a copy that has to be whole");
    Ok(())
}

#[rstest]
#[case::failed_precondition(StatusCode::PRECONDITION_FAILED)]
#[case::conflicting_write(StatusCode::CONFLICT)]
#[tokio::test]
async fn a_bodyless_rejection_of_a_conditional_creation_preserves_the_conflict(#[case] status: StatusCode) -> Result<(), BucketError> {
    let objects = Objects { rejection: Some((status, "")), ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let storage = ObjectStorage::from(server.storage().s3().clone());
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(&storage, "files", &archive).await?;
    let plan = storage.plan_bucket_restore("empty", archive.path(), bound).await?;
    let result = storage.restore_bucket("empty", archive.path(), &plan, bound).await;
    assert_matches!(
        (plan.conditions().add, result, objects.writes.load(Ordering::Relaxed)),
        (Some(Enforcement::Requested), Err(BucketError::Changed(_)), 1),
        "a compatible store rejected the creation with {status}"
    );
    Ok(())
}

#[tokio::test]
async fn a_create_only_retry_recognizes_a_held_key_without_an_error_body() -> Result<(), BucketError> {
    let objects = Objects { rejection: Some((StatusCode::PRECONDITION_FAILED, "")), ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let marker = NamedTempFile::new()?;
    let upload = Upload { content_type: "application/octet-stream", metadata: &[], create_only: true, lock: None };
    let stored = server.storage().upload("files", "row", marker.path(), upload).await?;
    assert_eq!((stored, objects.writes.load(Ordering::Relaxed)), (Uploaded::Held, 1));
    Ok(())
}

#[tokio::test]
async fn an_r2_restore_reports_the_delete_it_cannot_guard_before_writing() -> Result<(), BucketError> {
    let objects = Objects::default();
    let shared = objects.clone();
    let login = AccessKey { id: "id", secret: "secret", session_token: None };
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    let storage = ObjectStorage::cloudflare("http://store.example", login).configured(|config| config.http_client(client));
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(&storage, "empty", &archive).await?;
    let result = storage.plan_bucket_restore("files", archive.path(), bound).await;
    let Err(BucketError::Unsupported(plan)) = result else { return result.map(drop) };
    let conditions = RestoreConditions { provider: Provider::Cloudflare, add: None, replace: None, remove: Some(Enforcement::Unsupported), etag_omissions: plan.conditions().etag_omissions.clone() };
    assert_eq!((plan.conditions(), plan.changes()), (&conditions, BucketChanges { removed: 1, ..BucketChanges::default() }), "R2 has no conditional deletion for the extra object");
    assert_eq!(objects.writes.load(Ordering::Relaxed), 0, "a refused plan writes nothing");
    Ok(())
}
