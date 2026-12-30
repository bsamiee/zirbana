use core::future::pending;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::{collections::BTreeSet, sync::Arc, sync::nonpoison::Mutex};

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::primitives::{ByteStream, DateTime, SdkBody};
use aws_sdk_s3::types::ObjectLockRetentionMode;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use base64::{Engine, prelude::BASE64_STANDARD};
use futures::FutureExt;
use http::StatusCode;
use md5::{Digest, Md5};
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::{Outcome, online};
use zirbana_object_storage::transfers::{Condition, Properties, Upload, Uploaded};
use zirbana_object_storage::{Endpoint, ObjectStorage, buckets::backblaze};

use crate::documents::{BUCKET, BucketStore, KEY};

// --- [FIXTURES] ------------------------------------------------------------------------

const MULTIPART: u64 = 32 * 1024 * 1024;

const R2: &str = "https://0a1b.r2.cloudflarestorage.com";

fn with_properties(properties: Properties) -> Upload { Upload { properties, ..Upload::default() } }

#[derive(Debug, Clone, Default)]
struct Uploads {
    open: Arc<Mutex<BTreeSet<String>>>,
    refusals: Arc<AtomicUsize>,
    part: Arc<Notify>,
}

impl HttpConnector for Uploads {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let id = request.uri().split_once("uploadId=").map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_owned());
        let answered = |status: StatusCode, body: String| HttpConnectorFuture::ready(Ok(HttpResponse::new(status.into(), SdkBody::from(body))));
        match (request.method(), id) {
            ("POST", None) => {
                let mut open = self.open.lock();
                let id = format!("upload-{}", open.len());
                open.insert(id.clone());
                answered(StatusCode::OK, format!("<InitiateMultipartUploadResult><Bucket>{BUCKET}</Bucket><Key>video</Key><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"))
            }
            ("DELETE", Some(_)) if self.refusals.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_ok() =>
                answered(StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code></Error>".to_owned()),
            ("DELETE", Some(id)) => {
                self.open.lock().remove(&id);
                answered(StatusCode::NO_CONTENT, String::new())
            }
            _ => {
                self.part.notify_one();
                HttpConnectorFuture::new(pending())
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Frozen(Arc<AtomicUsize>);

impl HttpConnector for Frozen {
    fn call(&self, mut request: HttpRequest) -> HttpConnectorFuture {
        let (received, body) = (Arc::clone(&self.0), ByteStream::new(request.take_body()));
        HttpConnectorFuture::new(async move {
            body.collect().await.map_err(|broken| ConnectorError::io(broken.into()))?;
            received.fetch_add(1, Ordering::Relaxed);
            pending().await
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Current(&'static str);

impl HttpConnector for Current {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let status = match (request.method(), self.0) {
            ("HEAD", "") => StatusCode::NOT_FOUND,
            _ => StatusCode::OK,
        };
        let mut answer = HttpResponse::new(status.into(), SdkBody::empty());
        answer.headers_mut().insert("etag", self.0);
        HttpConnectorFuture::ready(Ok(answer))
    }
}

#[derive(Debug)]
struct LockedBucket;

impl HttpConnector for LockedBucket {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let contents = request.body().try_clone().and_then(|body| ByteStream::new(body).collect().now_or_never()?.ok()).map(|contents| BASE64_STANDARD.encode(Md5::digest(contents.into_bytes())));
        let is_unknown = request.headers().iter().any(|(name, _)| name.starts_with("x-amz-checksum") || name.starts_with("x-amz-sdk-checksum") || name == "x-amz-trailer");
        let (status, body) = match request.method() {
            _ if is_unknown => (StatusCode::BAD_REQUEST, "<Error><Code>InvalidArgument</Code><Message>Unsupported header received for this API call.</Message></Error>"),
            "PUT" if request.headers().get("content-md5") != contents.as_deref() =>
                (StatusCode::BAD_REQUEST, "<Error><Code>InvalidRequest</Code><Message>Missing required header for this request: Content-MD5</Message></Error>"),
            "POST" if request.uri().contains("uploads") => (StatusCode::OK, "<InitiateMultipartUploadResult><UploadId>upload</UploadId></InitiateMultipartUploadResult>"),
            "POST" => (StatusCode::OK, "<CompleteMultipartUploadResult><ETag>\"one\"</ETag></CompleteMultipartUploadResult>"),
            _ => (StatusCode::OK, ""),
        };
        let mut answer = HttpResponse::new(status.into(), SdkBody::from(body));
        answer.headers_mut().insert("etag", "\"one\"");
        answer.headers_mut().insert("x-amz-version-id", "v1");
        HttpConnectorFuture::ready(Ok(answer))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::deleted_at_once(0, true)]
#[case::deleted_on_the_second_request(1, true)]
#[case::never_deleted(usize::MAX, false)]
#[tokio::test]
async fn an_upload_nobody_waits_for_leaves_no_parts_behind_or_is_named(#[case] refusals: usize, #[case] is_ended: bool) -> Outcome {
    let uploads = Uploads { refusals: Arc::new(AtomicUsize::new(refusals)), ..Uploads::default() };
    let shared = uploads.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    let storage = ObjectStorage::compatible(&Endpoint::compatible("http://store.example", "us-east-1"), KEY).configured(|config| config.http_client(client));
    let file = NamedTempFile::new()?;
    file.as_file().set_len(MULTIPART)?;
    tokio::select! {
        stored = storage.upload(BUCKET, "video", file.path(), Upload::default()) => return Err(format!("no part is ever answered, and still {stored:?}").into()),
        () = uploads.part.notified() => {}
    }
    assert_eq!(uploads.open.lock().len(), 1, "the first part has reached the store");
    let (finished, open) = (storage.finished().await, uploads.open.lock().clone());
    assert_eq!((finished.is_ok(), open.is_empty()), (is_ended, is_ended), "{finished:?} with {open:?} open");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_store_that_freezes_with_a_whole_request_ends_the_transfer() -> Outcome {
    let (frozen, started) = (Frozen::default(), Instant::now());
    let shared = frozen.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    let storage = ObjectStorage::compatible(&Endpoint::compatible("http://store.example", "us-east-1"), KEY).configured(|config| config.http_client(client).retry_config(RetryConfig::disabled()));
    let file = NamedTempFile::new()?;
    file.as_file().set_len(3)?;
    let ended = timeout(Duration::from_hours(2), storage.upload(BUCKET, "row", file.path(), Upload::default())).await?;
    let error = ended.err().ok_or("an upload without an answer succeeded")?;
    assert!(!error.is_rejected(), "the store can have kept the object: {error:?}");
    assert!(frozen.0.load(Ordering::Relaxed) > 0 && started.elapsed() >= Duration::from_mins(5), "{error:?} after {:?}", started.elapsed());
    Ok(())
}

#[rstest]
#[case::checksum_where_none_is_compared("https://store.example", Upload { checksum: Some("AAAAAAAAAAA=".to_owned()), ..Upload::default() })]
#[case::tags_on_r2(R2, with_properties(Properties { tags: Some([("team".to_owned(), "media".to_owned())].into()), ..Properties::default() }))]
#[case::redirect_on_r2(R2, with_properties(Properties { website_redirect_location: Some("/row".to_owned()), ..Properties::default() }))]
#[tokio::test]
async fn an_upload_is_refused_where_the_store_would_drop_a_part_of_it(#[case] url: &str, #[case] upload: Upload) -> Outcome {
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(Current("\"one\"")));
    let storage = ObjectStorage::from_url(url, "auto", KEY).configured(|config| config.http_client(client));
    let refused = storage.upload(BUCKET, "row", NamedTempFile::new()?.path(), upload).await.err().as_ref().and_then(ProviderError::refusal);
    assert!(matches!(refused, Some(Refusal::Unsupported(_))), "{refused:?} at {url}");
    Ok(())
}

#[rstest]
#[case::with_a_lock_of_its_own(Some((ObjectLockRetentionMode::Compliance, DateTime::from_secs(4_102_444_800))))]
#[case::under_the_default_retention_of_the_bucket(None)]
fn a_locked_bucket_of_b2_gets_the_digest_it_asks_for_with_each_request(#[case] lock: Option<(ObjectLockRetentionMode, DateTime)>, #[values(3, 17 * 1024 * 1024)] size: u64) -> Outcome {
    online(BucketStore::default(), async |_| {
        let client = http_client_fn(move |_, _| SharedHttpConnector::new(LockedBucket));
        let storage = backblaze::Buckets::open(KEY).await?.storage.configured(|config| config.http_client(client));
        let file = NamedTempFile::new()?;
        file.as_file().set_len(size)?;
        let uploaded = storage.upload(BUCKET, "archive", file.path(), Upload { lock, ..Upload::default() }).await?;
        assert_eq!(uploaded, Uploaded::Stored { version: Some("v1".to_owned()) }, "{size} bytes");
        Ok(())
    })
}

#[rstest]
#[case::any(Condition::Any, "\"one\"", true)]
#[case::absent_key(Condition::Absent, "", true)]
#[case::taken_key(Condition::Absent, "\"one\"", false)]
#[case::reviewed_object(Condition::Matches("\"one\"".to_owned()), "\"one\"", true)]
#[case::object_replaced_since(Condition::Matches("\"one\"".to_owned()), "\"two\"", false)]
#[case::object_gone_since(Condition::Matches("\"one\"".to_owned()), "", false)]
fn a_store_without_conditions_is_asked_before_the_upload(#[case] condition: Condition, #[case] current: &'static str, #[case] is_stored: bool) -> Outcome {
    online(BucketStore::default(), async |_| {
        let client = http_client_fn(move |_, _| SharedHttpConnector::new(Current(current)));
        let storage = backblaze::Buckets::open(KEY).await?.storage.configured(|config| config.http_client(client));
        let file = NamedTempFile::new()?;
        let uploaded = storage.upload(BUCKET, "row", file.path(), Upload { condition, ..Upload::default() }).await?;
        assert_eq!(uploaded != Uploaded::PreconditionFailed, is_stored, "{uploaded:?} over {current}");
        Ok(())
    })
}
