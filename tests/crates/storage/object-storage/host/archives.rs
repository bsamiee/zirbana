use core::assert_matches;
use core::future::{pending, ready};
use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Arc;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketVersioningStatus, ObjectLockLegalHold, ObjectLockLegalHoldStatus, Tag, Tagging, VersioningConfiguration};
use base64::prelude::BASE64_STANDARD;
use crc_fast::CrcAlgorithm;
use futures::future::{BoxFuture, FutureExt};
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::ProviderError;
use zirbana_faults::{Failpoint, Fault, sweep};
use zirbana_object_storage::servers::Engine;
use zirbana_object_storage::transfers::{Condition, Upload, Uploaded};
use zirbana_object_storage::{BucketError, ObjectProperty, ObjectStorage};

use super::{Failure, MULTIPART, Started, swept};

// --- [VALUES] --------------------------------------------------------------------------

const KEY: &str = "row";

// --- [FIXTURES] ------------------------------------------------------------------------

fn checksum(contents: &[u8]) -> String { base64::Engine::encode(&BASE64_STANDARD, crc_fast::checksum(CrcAlgorithm::Crc64Nvme, contents).to_be_bytes()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [UPLOADS]

#[rstest]
#[tokio::test]
async fn a_store_refuses_an_upload_that_differs_from_its_checksum(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let started = Started::on(engine)?;
    let (storage, compatible, bucket) = (started.server.storage(), ObjectStorage::from(started.s3().clone()), started.bucket(false).await?);
    for size in [3, MULTIPART] {
        let (key, contents, mut file) = (size.to_string(), vec![7; size], NamedTempFile::new()?);
        file.write_all(&contents)?;
        let upload = async |expected: &[u8]| {
            let upload = Upload { condition: Condition::Absent, checksum: Some(checksum(expected)), ..Upload::default() };
            Ok::<_, Failure>(storage.object(&bucket, &key).upload(file.path(), upload).await)
        };
        let refused = upload(b"other contents").await?;
        assert!(refused.as_ref().is_err_and(ProviderError::is_rejected), "{size} bytes that differ from their checksum: {refused:?}");
        let open = storage.s3().list_multipart_uploads().bucket(&bucket).send().await?;
        assert_eq!(open.uploads().len(), 0, "a refused upload leaves no parts: {open:?}");
        assert_eq!(upload(&contents).await??, Uploaded::Stored { version: None }, "the key is still free for {size} bytes as expected");

        let stored = compatible.object(&bucket, "digested").upload(file.path(), Upload::default()).await?;
        let returned = storage.s3().get_object().bucket(&bucket).key("digested").send().await?.body.collect().await?.into_bytes();
        assert_eq!((stored, returned.len()), (Uploaded::Stored { version: None }, size), "each request carries the MD5 digest the server compares");
    }
    Ok(())
}

// --- [ARCHIVES]

#[rstest]
#[tokio::test]
async fn what_somebody_writes_before_any_write_of_a_restore_survives_it(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    const RIVAL: &[u8] = b"another writer";
    let (started, archive) = (Started::on(engine)?, NamedTempFile::new()?);
    let (storage, s3, source) = (started.server.storage(), started.s3(), started.bucket(false).await?);
    let put = |bucket: &str, contents: Vec<u8>| s3.put_object().bucket(bucket).key(KEY).body(contents.into()).send();
    for (archived, is_present) in [(None, true), (Some(8), false), (Some(8), true), (Some(MULTIPART), false), (Some(MULTIPART), true)] {
        if let Some(size) = archived {
            put(&source, vec![7; size]).await?;
        }
        storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?).await?.complete()?;
        let contested = sweep(Fault::DelayedRequest, 1, async |point| {
            let (bucket, contested) = (started.bucket(false).await?, started.behind(point));
            if is_present {
                put(&bucket, b"reviewed".to_vec()).await?;
            }
            let plan = storage.stage_bucket(&bucket, archive.path()).await?;
            let restoring = Box::pin(contested.storage().install_bucket(archive.path(), &plan));
            let (restored, written) = point.preempt(restoring, put(&bucket, RIVAL.to_vec())).await;
            written?;
            assert_matches!((point.is_reached(), &restored), (false, Some(Ok(_))) | (true, Some(Err(BucketError::Changed(_)))), "a restore of {archived:?} bytes over another writer");
            let current = s3.get_object().bucket(&bucket).key(KEY).send().await?.body.collect().await?.into_bytes();
            let open = s3.list_multipart_uploads().bucket(&bucket).send().await?;
            assert_eq!((current.as_ref(), open.uploads()), (RIVAL, &[][..]), "what is left in the bucket, with uploads nobody finishes");
            Ok::<_, Failure>(())
        });
        contested.await.map_err(|broken| format!("{}, {archived:?} bytes over an object: {is_present}: {:?}", broken.point, broken.source))?;
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_edit_that_leaves_the_etag_invalidates_a_reviewed_restore(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (started, archive) = (Started::on(engine)?, NamedTempFile::new()?);
    let (storage, s3, source, target) = (started.server.storage(), started.s3(), started.bucket(false).await?, started.bucket(true).await?);
    let put = |bucket: &str, key: &str| s3.put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"original")).send();
    put(&source, "caption").await?;
    storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?).await?.complete()?;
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
        let stale = storage.stage_bucket(&target, archive.path()).await?;
        edit.await?;
        let changed = storage.install_bucket(archive.path(), &stale).await;
        let edited = s3.head_object().bucket(&target).key("extra").send().await?;
        assert_matches!(changed, Err(BucketError::Changed(key)) if key == "extra" && stale.conditions().etag_omissions.contains(&property) && edited.e_tag() == extra.e_tag(), "an edit of {property}");
    }
    assert_matches!(storage.object(&target, "caption").head().await?, None, "a stale removal allowed an addition");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_restore_cut_at_any_write_is_finished_by_its_reviewed_plan(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (started, archive) = (Started::on(engine)?, NamedTempFile::new()?);
    let (storage, s3, source) = (started.server.storage(), started.s3(), started.bucket(false).await?);
    let put = |bucket: &str, key: &str, body: ByteStream| s3.put_object().bucket(bucket).key(key).body(body).send();
    put(&source, "caption", ByteStream::from_static(b"original")).await?;
    put(&source, "video", ByteStream::from(vec![7; MULTIPART])).await?;
    let saved = storage.snapshot_bucket(&source, |_| false).await?.capture(archive.reopen()?).await?.complete()?;
    let restoring = async |point: &Arc<Failpoint>| -> Result<(), Failure> {
        let bucket = started.bucket(false).await?;
        put(&bucket, "video", ByteStream::from_static(b"replacement")).await?;
        put(&bucket, "extra", ByteStream::from_static(b"extra")).await?;
        let plan = storage.stage_bucket(&bucket, archive.path()).await?;
        let ended = point.run(Box::pin(started.behind(point).storage().install_bucket(archive.path(), &plan))).await;
        for run in ["the next run", "a further run"] {
            let restored = Box::pin(storage.install_bucket(archive.path(), &plan)).await.map_err(|failure| format!("{failure:?} in {run} after {ended:?}"))?;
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
    let (started, archive) = (Started::on(engine)?, NamedTempFile::new()?);
    let (storage, s3, [bucket, copy]) = (started.server.storage(), started.s3(), [started.bucket(false).await?, started.bucket(false).await?]);
    let versioning = VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build();
    s3.put_bucket_versioning().bucket(&bucket).versioning_configuration(versioning).send().await?;
    let put = |key: &str, contents: &'static [u8]| s3.put_object().bucket(&bucket).key(key).body(ByteStream::from_static(contents)).send();
    for key in ["replaced", "deleted", "omitted"] {
        put(key, b"before").await?;
    }
    let snapshot = storage.snapshot_bucket(&bucket, |key| key == b"omitted").await?;
    put("replaced", b"after").await?;
    put("added", b"after").await?;
    storage.object(&bucket, "deleted").delete().await?;
    let is_versioned = snapshot.is_versioned();
    snapshot.capture(archive.reopen()?).await?.complete()?;

    let plan = storage.stage_bucket(&copy, archive.path()).await?;
    storage.install_bucket(archive.path(), &plan).await?;
    for key in ["replaced", "deleted"] {
        let contents = s3.get_object().bucket(&copy).key(key).send().await?.body.collect().await?.into_bytes();
        assert_eq!(contents.as_ref(), b"before", "`{key}` as the snapshot saw it");
    }
    assert_eq!(s3.list_objects_v2().bucket(&copy).send().await?.key_count, Some(2), "neither the omitted object nor one written later is in the copy");

    let unversioned = storage.snapshot_bucket(&copy, |_| false).await?;
    assert_eq!((is_versioned, unversioned.is_versioned()), (true, false), "whether writers may go on after the listing, in the bucket with versions and in its copy without");
    storage.object(&copy, "deleted").delete().await?;
    let partial = unversioned.capture(tempfile::tempfile()?).await?;
    assert_eq!((partial.archive.objects, partial.changed.as_slice()), (1, ["deleted".to_owned()].as_slice()), "an object that went before it was read");
    assert_matches!(partial.complete(), Err(BucketError::Changed(_)), "a copy that has to be whole");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_rehearsal_leaves_no_bucket_behind_however_it_ends(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    const SCRATCH: &str = "rehearsal";
    let (started, [archive, damaged]) = (Started::on(engine)?, [NamedTempFile::new()?, NamedTempFile::new()?]);
    let (server, storage, bucket) = (&started.server, started.server.storage(), started.bucket(false).await?);
    let put = |bucket: &str, key: &str| storage.s3().put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"row")).send();
    put(&bucket, KEY).await?;
    let captured = storage.snapshot_bucket(&bucket, |_| false).await?.capture(archive.reopen()?).await?.complete()?;
    fs_err::write(damaged.path(), b"no archive")?;

    server.create_bucket(SCRATCH).await?;
    put(SCRATCH, "left by a killed rehearsal").await?;
    assert_eq!(server.rehearse(SCRATCH, archive.path(), pending()).await?, Some(captured));
    assert_eq!(server.rehearse(SCRATCH, archive.path(), ready(())).await?, None, "a rehearsal stopped at its start");
    assert_matches!(server.rehearse(SCRATCH, damaged.path(), pending()).await, Err(BucketError::File(_)), "a file that is no archive");
    assert_eq!(storage.bucket_names().await?, BTreeSet::from([bucket]));
    Ok(())
}
