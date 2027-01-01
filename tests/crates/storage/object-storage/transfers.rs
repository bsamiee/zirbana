use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, time::Duration};
use std::sync::Arc;

use aws_sdk_s3::{config::retry::RetryConfig, types::ObjectLockRetentionMode};
use base64::{Engine, prelude::BASE64_STANDARD};
use http::header::ETAG;
use http::{Method, Response, StatusCode};
use jiff::Timestamp;
use md5::{Digest, Md5};
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use zirbana_accounts::Refusal;
use zirbana_accounts_tests::{Bytes, Outcome, reply};
use zirbana_object_storage::transfers::{Condition, Properties, Upload, Uploaded};

use crate::store::{Contents, Store};
use crate::{B2, BUCKET, R2, STORE, storage};

// --- [FIXTURES] ------------------------------------------------------------------------

fn file_of(size: u64) -> Outcome<NamedTempFile> {
    let file = NamedTempFile::new()?;
    file.as_file().set_len(size)?;
    Ok(file)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::deleted_on_the_second_request(1, true)]
#[case::never_deleted(usize::MAX, false)]
#[tokio::test]
async fn an_upload_nobody_waits_for_leaves_no_parts_behind_or_is_named(#[case] refusals: usize, #[case] is_ended: bool) -> Outcome {
    let (deletions, part) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    let (deleted, received) = (Arc::clone(&deletions), Arc::clone(&part));
    let storage = storage(STORE, move |request| match *request.method() {
        Method::POST => Some(reply(StatusCode::OK, "<InitiateMultipartUploadResult><UploadId>upload</UploadId></InitiateMultipartUploadResult>")),
        Method::DELETE if deleted.fetch_add(1, Ordering::Relaxed) < refusals => Some(reply(StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code></Error>")),
        Method::DELETE => Some(reply(StatusCode::NO_CONTENT, "")),
        _ => {
            received.notify_one();
            None
        }
    });
    let file = file_of(32 << 20)?;
    tokio::select! {
        stored = storage.object(BUCKET, "video").upload(file.path(), Upload::default()) => return Err(format!("no part is ever answered, and still {stored:?}").into()),
        () = part.notified() => {}
    }
    let finished = storage.finished().await;
    assert_eq!((finished.is_ok(), deletions.load(Ordering::Relaxed) > refusals), (is_ended, is_ended), "{finished:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_store_that_freezes_with_a_whole_request_ends_the_transfer() -> Outcome {
    let (started, storage) = (Instant::now(), storage(STORE, |_| None).configured(|config| config.retry_config(RetryConfig::disabled())));
    let ended = timeout(Duration::from_hours(2), storage.object(BUCKET, "row").upload(file_of(3)?.path(), Upload::default())).await?;
    let error = ended.err().ok_or("an upload without an answer succeeded")?;
    assert!(!error.is_rejected() && started.elapsed() >= Duration::from_mins(5), "the store can have kept the object: {error:?} after {:?}", started.elapsed());
    Ok(())
}

#[rstest]
#[case::checksum_where_none_is_compared(STORE, Upload { checksum: Some("AAAAAAAAAAA=".to_owned()), ..Upload::default() })]
#[case::tags_on_r2(R2, Upload { properties: Properties { tags: Some([("team".to_owned(), "media".to_owned())].into()), ..Properties::default() }, ..Upload::default() })]
#[case::redirect_on_r2(R2, Upload { properties: Properties { website_redirect_location: Some("/row".to_owned()), ..Properties::default() }, ..Upload::default() })]
#[tokio::test]
async fn an_upload_is_refused_where_the_store_would_drop_a_part_of_it(#[case] url: &str, #[case] upload: Upload) -> Outcome {
    let uploaded = Store::default().open(url).object(BUCKET, "row").upload(file_of(0)?.path(), upload).await;
    assert_matches!(uploaded.err().and_then(|error| error.refusal()), Some(Refusal::Unsupported(_)));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_locked_bucket_of_b2_gets_the_digest_it_asks_for_with_each_request(#[values(3, 17 << 20)] size: u64) -> Outcome {
    let storage = storage(B2, |request| {
        let (headers, digest) = (request.headers(), BASE64_STANDARD.encode(Md5::digest(request.body())));
        let has_checksum = headers.keys().any(|name| ["x-amz-checksum", "x-amz-sdk-checksum", "x-amz-trailer"].iter().any(|unknown| name.as_str().starts_with(unknown)));
        let is_digested = headers.get("content-md5").is_some_and(|sent| sent.as_bytes() == digest.as_bytes());
        let body = match *request.method() {
            Method::PUT if !is_digested => return Some(reply(StatusCode::BAD_REQUEST, "<Error><Code>InvalidRequest</Code></Error>")),
            _ if has_checksum => return Some(reply(StatusCode::BAD_REQUEST, "<Error><Code>InvalidArgument</Code></Error>")),
            Method::POST if request.uri().query().is_some_and(|query| query.contains("uploads")) => "<InitiateMultipartUploadResult><UploadId>upload</UploadId></InitiateMultipartUploadResult>",
            Method::POST => "<CompleteMultipartUploadResult><ETag>\"one\"</ETag></CompleteMultipartUploadResult>",
            _ => "",
        };
        Response::builder().header(ETAG, "\"one\"").header("x-amz-version-id", "v1").body(Bytes::from(body)).ok()
    });
    let lock = Some((ObjectLockRetentionMode::Compliance, Timestamp::constant(4_102_444_800, 0)));
    let uploaded = storage.object(BUCKET, "archive").upload(file_of(size)?.path(), Upload { lock, ..Upload::default() }).await?;
    assert_eq!(uploaded, Uploaded::Stored { version: Some("v1".to_owned()) }, "{size} bytes");
    Ok(())
}

#[rstest]
#[case::absent_key(Condition::Absent, None, true)]
#[case::taken_key(Condition::Absent, Some("one"), false)]
#[case::reviewed_object(Condition::Matches("\"one\"".to_owned()), Some("one"), true)]
#[case::object_replaced_since(Condition::Matches("\"one\"".to_owned()), Some("two"), false)]
#[case::object_gone_since(Condition::Matches("\"one\"".to_owned()), None, false)]
#[tokio::test]
async fn a_store_without_conditions_is_asked_before_the_upload(#[case] condition: Condition, #[case] current: Option<&'static str>, #[case] is_stored: bool) -> Outcome {
    let store = Store::from(Contents { objects: current.map(|etag| ("row".to_owned(), etag)).into_iter().collect(), ..Contents::default() });
    let uploaded = store.open(B2).object(BUCKET, "row").upload(file_of(0)?.path(), Upload { condition, ..Upload::default() }).await?;
    let left = if is_stored { Some("uploaded") } else { current };
    assert_eq!((uploaded != Uploaded::PreconditionFailed, store.objects().get("row").copied()), (is_stored, left), "{uploaded:?} over {current:?}");
    Ok(())
}
