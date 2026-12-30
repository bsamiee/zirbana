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
use aws_smithy_runtime_api::client::{http::SharedHttpClient, result::ConnectorError};
use aws_types::SdkConfig;
use http::{StatusCode, header};
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::Provider;
use zirbana_accounts_tests::{Outcome, online};
use zirbana_object_storage::buckets::backblaze;
use zirbana_object_storage::servers::{Engine, Server};
use zirbana_object_storage::transfers::{Condition, Upload, Uploaded};
use zirbana_object_storage::{BucketArchive, BucketChanges, BucketError, Enforcement, ObjectProperty, ObjectStorage, RestoreConditions};

use crate::documents::{BucketStore, KEY};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Objects {
    writes: Arc<AtomicUsize>,
    contents: Arc<AtomicUsize>,
    checksum: Option<&'static str>,
    author: &'static str,
    hold: Option<ObjectLockLegalHoldStatus>,
    rejection: Option<(StatusCode, &'static str)>,
    missing_at_download: bool,
    is_unconditional: bool,
    loses_first_answer: bool,
}

impl HttpConnector for Objects {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        self.contents.fetch_add(usize::from(request.method() == "GET" && request.uri().contains("/files/row") && !request.uri().contains("tagging")), Ordering::Relaxed);
        let writes = self.writes.load(Ordering::Relaxed);
        let is_restored = self.loses_first_answer && writes > 0;
        let (status, body) = match request.method() {
            "GET" if request.uri().contains("versioning") => (StatusCode::OK, "<VersioningConfiguration/>"),
            "GET" if request.uri().contains("tagging") => (StatusCode::OK, "<Tagging><TagSet/></Tagging>"),
            "GET" if request.uri().contains("list-type=") && (is_restored || request.uri().contains("/files") && writes == 0) =>
                (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>row</Key><ETag>\"one\"</ETag></Contents></ListBucketResult>"),
            "GET" if request.uri().contains("list-type=") => (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"),
            "GET" | "HEAD" if request.uri().contains("/empty/") && !is_restored => (StatusCode::NOT_FOUND, ""),
            "GET" | "HEAD" if self.missing_at_download && request.headers().get(header::IF_MATCH).is_some() => (StatusCode::NOT_FOUND, ""),
            "GET" | "HEAD" => (StatusCode::OK, ""),
            _ => {
                self.writes.fetch_add(1, Ordering::Relaxed);
                match (request.method(), request.headers().get(header::IF_MATCH), request.headers().get(header::IF_NONE_MATCH)) {
                    ("PUT", None, Some("*")) if self.loses_first_answer && writes == 0 => return HttpConnectorFuture::ready(Err(ConnectorError::io("the connection is gone".into()))),
                    ("PUT", None, Some("*")) if self.loses_first_answer => (StatusCode::PRECONDITION_FAILED, ""),
                    ("DELETE", None, None) if self.is_unconditional => (StatusCode::NO_CONTENT, ""),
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
        self.checksum.iter().for_each(|checksum| {
            reply.headers_mut().insert("x-amz-checksum-crc64nvme", *checksum);
            reply.headers_mut().insert("x-amz-checksum-type", "FULL_OBJECT");
        });
        self.hold.iter().for_each(|hold| {
            reply.headers_mut().insert("x-amz-object-lock-legal-hold", hold.as_str().to_owned());
        });
        HttpConnectorFuture::ready(Ok(reply))
    }
}

impl Objects {
    fn client(&self) -> SharedHttpClient {
        let shared = self.clone();
        http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()))
    }

    fn config(&self) -> SdkConfig {
        SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(self.client())
            .region(Region::from_static("us-east-1"))
            .endpoint_url("http://store.example")
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new("id", "secret", None, None, "case")))
            .build()
    }
}

async fn archive_bucket(storage: &ObjectStorage, bucket: &str, archive: &NamedTempFile) -> Result<BucketArchive, BucketError> {
    storage.snapshot_bucket(bucket, |_| false).await?.capture(archive.reopen()?, NonZero::<usize>::MIN).await?.complete()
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
    let reviewed = source.storage().stage_bucket("files", archive.path(), bound).await?;
    let result = target.storage().install_bucket(archive.path(), &reviewed, bound).await;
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
    let plan = source.storage().stage_bucket("files", archive.path(), bound).await?;
    let edited = edit(objects);
    let target = Server::new(Engine::Seaweedfs, &edited.config());
    let result = target.storage().install_bucket(archive.path(), &plan, bound).await;
    assert_matches!(
        (result, edited.writes.load(Ordering::Relaxed)),
        (Err(BucketError::Changed(_)), 0) if plan.conditions().etag_omissions.contains(&property),
        "changed {property} with the same ETag, version and time"
    );
    let fresh = target.storage().stage_bucket("files", archive.path(), bound).await?;
    target.storage().install_bucket(archive.path(), &fresh, bound).await?;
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
    let plan = storage.stage_bucket("files", archive.path(), bound).await?;
    let result = storage.install_bucket(archive.path(), &plan, bound).await;
    assert_matches!((result, objects.writes.load(Ordering::Relaxed)), (Err(BucketError::Transfer(error)), 1) if error.status() == Some(StatusCode::NOT_FOUND), "lost destination");
    Ok(())
}

#[tokio::test]
async fn an_omitted_key_is_neither_read_nor_archived() -> Result<(), BucketError> {
    let objects = Objects { missing_at_download: true, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let archived = server.storage().snapshot_bucket("files", |key| key == b"row").await?.capture(archive.reopen()?, bound).await?.complete()?;
    let plan = server.storage().stage_bucket("empty", archive.path(), bound).await?;
    assert_eq!((archived, plan.changes()), (BucketArchive { objects: 0, bytes: 0 }, BucketChanges::default()), "the only object of the bucket stays behind");
    Ok(())
}

#[tokio::test]
async fn a_key_lost_between_listing_and_download_is_named_and_left_out() -> Result<(), BucketError> {
    let objects = Objects { missing_at_download: true, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let captured = server.storage().snapshot_bucket("files", |_| false).await?.capture(tempfile::tempfile()?, NonZero::<usize>::MIN).await?;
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
    let plan = storage.stage_bucket("empty", archive.path(), bound).await?;
    let result = storage.install_bucket(archive.path(), &plan, bound).await;
    assert_matches!(
        (plan.conditions().add, result, objects.writes.load(Ordering::Relaxed)),
        (Some(Enforcement::Requested), Err(BucketError::Changed(_)), 1),
        "a compatible store rejected the creation with {status}"
    );
    Ok(())
}

#[tokio::test]
async fn a_taken_key_is_recognized_without_an_error_body() -> Result<(), BucketError> {
    let objects = Objects { rejection: Some((StatusCode::PRECONDITION_FAILED, "")), ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let marker = NamedTempFile::new()?;
    let upload = Upload { condition: Condition::Absent, ..Upload::default() };
    let stored = server.storage().upload("files", "row", marker.path(), upload).await?;
    assert_eq!((stored, objects.writes.load(Ordering::Relaxed)), (Uploaded::PreconditionFailed, 1));
    Ok(())
}

#[tokio::test]
async fn an_r2_restore_reports_the_delete_it_cannot_guard_before_writing() -> Result<(), BucketError> {
    let objects = Objects::default();
    let storage = ObjectStorage::cloudflare("http://store.example", KEY).configured(|config| config.http_client(objects.client()));
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    archive_bucket(&storage, "empty", &archive).await?;
    let result = storage.stage_bucket("files", archive.path(), bound).await;
    let Err(BucketError::Unsupported(plan)) = result else { return result.map(drop) };
    let conditions = RestoreConditions { provider: Provider::Cloudflare, add: None, replace: None, remove: Some(Enforcement::Unsupported), etag_omissions: plan.conditions().etag_omissions.clone() };
    assert_eq!((plan.conditions(), plan.changes()), (&conditions, BucketChanges { removed: 1, ..BucketChanges::default() }), "R2 has no conditional deletion for the extra object");
    assert_eq!(objects.writes.load(Ordering::Relaxed), 0, "a refused plan writes nothing");
    Ok(())
}

#[test]
fn a_restore_onto_b2_removes_without_a_condition_and_tells_the_reviewer() -> Outcome {
    online(BucketStore::default(), async |_| {
        let objects = Objects { is_unconditional: true, ..Objects::default() };
        let storage = backblaze::Buckets::open(KEY).await?.storage.configured(|config| config.http_client(objects.client()));
        let archive = NamedTempFile::new()?;
        let bound = NonZero::<usize>::MIN;
        archive_bucket(&storage, "empty", &archive).await?;
        let plan = storage.stage_bucket("files", archive.path(), bound).await?;
        storage.install_bucket(archive.path(), &plan, bound).await?;
        assert_eq!((plan.conditions().remove, objects.writes.load(Ordering::Relaxed)), (Some(Enforcement::Recoverable), 1), "B2 keeps the removed object as a version");
        Ok(())
    })
}

#[tokio::test]
async fn an_object_is_restored_although_the_answer_to_its_upload_was_lost() -> Result<(), BucketError> {
    let objects = Objects { loses_first_answer: true, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let storage = server.storage();
    let archive = NamedTempFile::new()?;
    let bound = NonZero::<usize>::MIN;
    let archived = archive_bucket(storage, "files", &archive).await?;
    let plan = storage.stage_bucket("empty", archive.path(), bound).await?;
    assert_eq!((plan.changes().added, storage.install_bucket(archive.path(), &plan, bound).await?), (1, archived), "the repeated upload is refused, as the first one is stored");
    Ok(())
}

#[rstest]
#[case::with_a_checksum_of_the_whole_object(Some("AAAAAAAAAAA="), 0)]
#[case::without_a_checksum(None, 1)]
#[tokio::test]
async fn contents_are_read_again_only_where_the_store_keeps_no_checksum(#[case] checksum: Option<&'static str>, #[case] reads: usize) -> Result<(), BucketError> {
    let objects = Objects { checksum, ..Objects::default() };
    let server = Server::new(Engine::Rustfs, &objects.config());
    let archive = NamedTempFile::new()?;
    archive_bucket(server.storage(), "files", &archive).await?;
    let before = objects.contents.load(Ordering::Relaxed);
    let plan = server.storage().stage_bucket("files", archive.path(), NonZero::<usize>::MIN).await?;
    assert_eq!((plan.changes(), objects.contents.load(Ordering::Relaxed) - before), (BucketChanges::default(), reads));
    Ok(())
}

#[rstest]
#[case::cut_after_its_first_entry(|archive: Vec<u8>| archive.into_iter().take(1024).collect())]
#[case::without_its_count(|_| vec![0; 1024])]
#[case::no_archive_at_all(|_| b"row".to_vec())]
#[tokio::test]
async fn a_damaged_archive_is_refused_before_the_bucket_changes(#[case] damage: fn(Vec<u8>) -> Vec<u8>) -> Result<(), BucketError> {
    let objects = Objects::default();
    let server = Server::new(Engine::Rustfs, &objects.config());
    let archive = NamedTempFile::new()?;
    archive_bucket(server.storage(), "files", &archive).await?;
    fs_err::write(archive.path(), damage(fs_err::read(archive.path())?))?;
    let staged = server.storage().stage_bucket("empty", archive.path(), NonZero::<usize>::MIN).await;
    assert_matches!(staged, Err(BucketError::Entry(_) | BucketError::File(_) | BucketError::Decode(_)), "a damaged archive");
    Ok(())
}
