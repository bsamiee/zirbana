use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use http::StatusCode;
use jiff::Timestamp;
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::{ProviderError, Status};
use zirbana_accounts_tests::reply;
use zirbana_object_storage::{BucketChanges, BucketError, Enforcement, ObjectStorage};

use crate::store::{Contents, OpenUpload, Store};
use crate::{B2, BUCKET, R2, S3, STORE, storage};

// --- [FIXTURES] ------------------------------------------------------------------------

fn holding(objects: impl IntoIterator<Item = String>) -> Contents { Contents { objects: objects.into_iter().map(|key| (key, "listed")).collect(), ..Contents::default() } }

async fn archived(storage: &ObjectStorage) -> Result<NamedTempFile, BucketError> {
    let archive = NamedTempFile::new()?;
    storage.snapshot_bucket(BUCKET, |_| false).await?.capture(archive.reopen()?).await?;
    Ok(archive)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELETION]

#[rstest]
#[case::replaced_in_a_batch(S3, "", 2, Some("000001"))]
#[case::replaced_with_a_request_for_each(STORE, "", 2, Some("000001"))]
#[case::replaced_without_a_version_of_its_own(S3, "<Status>Suspended</Status>", 2, Some("000001"))]
#[case::more_than_one_round_of_listings(R2, "", 64_500, None)]
#[tokio::test]
async fn an_emptied_bucket_keeps_only_what_was_replaced_since_its_listing(#[case] url: &str, #[case] versioning: &str, #[case] count: u32, #[case] replaced: Option<&'static str>) {
    let settings = [("versioning".to_owned(), format!("<VersioningConfiguration>{versioning}</VersioningConfiguration>"))].into();
    let store = Store::from(Contents { settings, replaced, ..holding((0..count).map(|number| format!("{number:06}"))) });
    let refused = store.open(url).empty(BUCKET).await.err().map(|error| error.status());
    assert_eq!(refused, replaced.map(|_| Status::Changed), "the caller hears that the bucket is not empty");
    assert_eq!(store.objects(), replaced.map(|key| (key.to_owned(), "replaced")).into_iter().collect::<BTreeMap<_, _>>());
}

#[rstest]
#[case::object_that_is_gone("NoSuchKey", Ok(()))]
#[case::bucket_that_is_gone("NoSuchBucket", Err(ErrorKind::InvalidInput))]
#[tokio::test]
async fn a_deletion_is_done_where_the_object_is_gone_and_refused_where_its_bucket_is(#[case] code: &'static str, #[case] want: Result<(), ErrorKind>) {
    let storage = storage(STORE, move |_| Some(reply(StatusCode::NOT_FOUND, format!("<Error><Code>{code}</Code></Error>"))));
    assert_eq!(storage.object(BUCKET, "row").delete().await.map_err(|error| error.kind()), want, "a store that answers {code}");
}

#[tokio::test]
async fn an_upload_is_aborted_once_it_is_selected_and_receives_nothing_more() -> Result<(), ProviderError> {
    let at = |second| Timestamp::UNIX_EPOCH + Duration::from_secs(second);
    let uploads = [("idle", "video", 10, 20), ("receiving", "video", 10, 50), ("late", "video", 60, 60), ("another", "audio", 10, 20)];
    let uploads = uploads.map(|(id, key, begun, received)| (id, OpenUpload { key, begun: at(begun), received: at(received) }));
    let store = Store::from(Contents { uploads: uploads.into(), ..Contents::default() });
    let failed = store.open(STORE).abort_uploads(BUCKET, "", |key, received| key == "video" && received <= at(40)).await?;
    assert_matches!(failed.as_slice(), []);
    assert_eq!(store.change(|contents| contents.uploads.keys().copied().collect::<BTreeSet<_>>()), ["another", "late", "receiving"].into());
    Ok(())
}

// --- [ARCHIVES]

#[rstest]
#[case::r2_would_keep_nothing_of_it(R2, Enforcement::Unsupported, true)]
#[case::b2_keeps_it_as_a_version(B2, Enforcement::Recoverable, false)]
#[tokio::test]
async fn a_removal_the_store_cannot_guard_is_refused_unless_it_can_be_undone(#[case] url: &str, #[case] remove: Enforcement, #[case] is_left: bool) -> Result<(), BucketError> {
    let store = Store::from(holding(["row".to_owned()]));
    let (storage, archive) = (store.open(url), archived(&Store::default().open(url)).await?);
    let plan = match storage.stage_bucket(BUCKET, archive.path()).await {
        Err(BucketError::Unsupported(plan)) => *plan,
        staged => {
            let plan = staged?;
            storage.install_bucket(archive.path(), &plan).await?;
            plan
        }
    };
    assert_eq!((plan.changes(), plan.conditions().remove), (BucketChanges { removed: 1, ..BucketChanges::default() }, Some(remove)), "what the reviewer reads");
    assert_eq!(store.objects().contains_key("row"), is_left, "whether the object is still there");
    Ok(())
}

#[rstest]
#[case::its_tags(|contents: &mut Contents| contents.tags = "<Tag><Key>owner</Key><Value>editor</Value></Tag>")]
#[case::its_legal_hold(|contents: &mut Contents| contents.is_held = true)]
#[tokio::test]
async fn an_edit_that_leaves_the_etag_invalidates_a_reviewed_restore(#[case] edit: fn(&mut Contents)) -> Result<(), BucketError> {
    let store = Store::from(holding(["row".to_owned()]));
    let (storage, archive) = (store.open(STORE), archived(&Store::default().open(STORE)).await?);
    let plan = storage.stage_bucket(BUCKET, archive.path()).await?;
    store.change(edit);
    assert_matches!(storage.install_bucket(archive.path(), &plan).await, Err(BucketError::Changed(key)) if key == "row");
    assert!(store.objects().contains_key("row"), "the edit of somebody else is still there");
    Ok(())
}

#[rstest]
#[case::cut_within_its_first_object(|archive: Vec<u8>| archive.into_iter().take(1024).collect())]
#[case::without_its_count(|_: Vec<u8>| vec![0; 1024])]
#[tokio::test]
async fn a_damaged_archive_is_refused_before_the_bucket_changes(#[case] damage: fn(Vec<u8>) -> Vec<u8>) -> Result<(), BucketError> {
    let storage = Store::from(holding(["row".to_owned()])).open(STORE);
    let archive = archived(&storage).await?;
    fs_err::write(archive.path(), damage(fs_err::read(archive.path())?))?;
    let staged = storage.stage_bucket(BUCKET, archive.path()).await;
    assert_matches!(staged, Err(BucketError::Entry(_) | BucketError::File(_) | BucketError::Decode(_)), "a bucket would lose what the archive lacks");
    Ok(())
}
