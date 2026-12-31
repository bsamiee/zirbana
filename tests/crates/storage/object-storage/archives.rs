use core::{assert_matches, num::NonZero};
use std::sync::{Arc, nonpoison::Mutex};

use http::header::{CONTENT_LENGTH, ETAG, IF_MATCH, LAST_MODIFIED};
use http::{Method, Response, StatusCode};
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts_tests::{Bytes, reply};
use zirbana_object_storage::{BucketChanges, BucketError, Enforcement, ObjectStorage};

use crate::{B2, BUCKET, R2, STORE, asked, storage};

// --- [VALUES] --------------------------------------------------------------------------

const EMPTY: &str = "empty";
const ONE: NonZero<usize> = NonZero::<usize>::MIN;

// --- [FIXTURES] ------------------------------------------------------------------------

type Object = Arc<Mutex<Option<&'static str>>>;

fn one_object(url: &str) -> (ObjectStorage, Object) {
    let object = Arc::new(Mutex::new(Some("<Contents><Key>row</Key><ETag>\"one\"</ETag></Contents>")));
    let stored = Arc::clone(&object);
    let storage = storage(url, move |request| match (request.method(), request.headers().contains_key(IF_MATCH)) {
        (&Method::DELETE, true) => Some(reply(StatusCode::BAD_REQUEST, "<Error><Code>InvalidRequest</Code></Error>")),
        (&Method::DELETE, false) => {
            *stored.lock() = None;
            Some(reply(StatusCode::NO_CONTENT, ""))
        }
        _ if asked(request, "versioning").is_some() => Some(reply(StatusCode::OK, "<VersioningConfiguration/>")),
        _ if asked(request, "tagging").is_some() => Some(reply(StatusCode::OK, "<Tagging><TagSet/></Tagging>")),
        _ if asked(request, "list-type").is_some() => {
            let listed = stored.lock().filter(|_| !request.uri().path().contains(EMPTY)).unwrap_or_default();
            Some(reply(StatusCode::OK, format!("<ListBucketResult><IsTruncated>false</IsTruncated>{listed}</ListBucketResult>")))
        }
        _ => {
            let answer = Response::builder().header(CONTENT_LENGTH, 0).header(ETAG, "\"one\"").header(LAST_MODIFIED, "Sun, 06 Nov 1994 08:49:37 GMT").header("x-amz-version-id", "v1");
            answer.body(Bytes::new()).ok()
        }
    });
    (storage, object)
}

async fn archived(storage: &ObjectStorage, bucket: &str) -> Result<NamedTempFile, BucketError> {
    let archive = NamedTempFile::new()?;
    storage.snapshot_bucket(bucket, |_| false).await?.capture(archive.reopen()?, ONE).await?.complete()?;
    Ok(archive)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::r2_would_keep_nothing_of_it(R2, Enforcement::Unsupported, true)]
#[case::b2_keeps_it_as_a_version(B2, Enforcement::Recoverable, false)]
#[tokio::test]
async fn a_removal_the_store_cannot_guard_is_refused_unless_it_can_be_undone(#[case] url: &str, #[case] remove: Enforcement, #[case] is_left: bool) -> Result<(), BucketError> {
    let (storage, object) = one_object(url);
    let archive = archived(&storage, EMPTY).await?;
    let plan = match storage.stage_bucket(BUCKET, archive.path(), ONE).await {
        Err(BucketError::Unsupported(plan)) => *plan,
        staged => {
            let plan = staged?;
            storage.install_bucket(archive.path(), &plan, ONE).await?;
            plan
        }
    };
    assert_eq!((plan.changes(), plan.conditions().remove), (BucketChanges { removed: 1, ..BucketChanges::default() }, Some(remove)), "what the reviewer reads");
    assert_eq!(object.lock().is_some(), is_left, "whether the object is still there");
    Ok(())
}

#[rstest]
#[case::cut_within_its_first_object(|archive: Vec<u8>| archive.into_iter().take(1024).collect())]
#[case::without_its_count(|_: Vec<u8>| vec![0; 1024])]
#[case::no_archive_at_all(|_: Vec<u8>| b"row".to_vec())]
#[tokio::test]
async fn a_damaged_archive_is_refused_before_the_bucket_changes(#[case] damage: fn(Vec<u8>) -> Vec<u8>) -> Result<(), BucketError> {
    let (storage, _) = one_object(STORE);
    let archive = archived(&storage, BUCKET).await?;
    fs_err::write(archive.path(), damage(fs_err::read(archive.path())?))?;
    let staged = storage.stage_bucket(BUCKET, archive.path(), ONE).await;
    assert_matches!(staged, Err(BucketError::Entry(_) | BucketError::File(_) | BucketError::Decode(_)), "a bucket would lose what the archive lacks");
    Ok(())
}
