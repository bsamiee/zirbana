use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{MultipartUpload, Part};
use aws_sdk_s3::{Client, config::retry::RetryConfig};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::Refusal;
use zirbana_backup::{Archive, Capture, Defect, Hold, Repository, RepositoryError, S3, Unread};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, opened, subject};
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line, sweep, wire};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn create_lockable_bucket() -> Result<(Arc<S3>, impl Fn(&Arc<Line>) -> Arc<S3>), Box<dyn Error>> {
    let (login, secret) = ("administrator", "administrator-secret");
    let endpoint = store(Store::Seaweedfs, login, secret)?;
    let connect = move |line: &Arc<Line>| {
        let config = Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), line))
            .region(Region::from_static("us-east-1"))
            .endpoint_url(endpoint.as_str())
            .credentials_provider(Credentials::new(login, secret, None, None, "case"))
            .retry_config(RetryConfig::disabled())
            .force_path_style(true);
        Arc::new(S3 { storage: Client::from_conf(config.build()).into(), bucket: "archives".to_owned() })
    };
    let archives = connect(&Arc::new(Line::intact()));
    archives.storage.s3().create_bucket().bucket(&archives.bucket).object_lock_enabled_for_bucket(true).send().await?;
    Ok((archives, connect))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn interrupted_backups_preserve_archives_and_active_uploads() -> Result<(), Box<dyn Error>> {
    let (archives, connect) = create_lockable_bucket().await?;
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        sweep(fault, 4, async |line| a_cut_backup_keeps_what_it_reports(line, &format!("{}/", Uuid::new_v4()), archives.clone(), connect(line)).await).await?;
    }

    let (s3, bucket, orders) = (archives.storage.s3(), &archives.bucket, subject("orders"));
    let repository = Repository::new(archives.clone(), "open/".to_owned(), FORMAT);
    let [idle, live] = [1, 2].map(|id| repository.key(&orders, Uuid::from_u128(id)));
    s3.create_multipart_upload().bucket(bucket).key(idle).send().await?;
    let upload = s3.create_multipart_upload().bucket(bucket).key(&live).send().await?.upload_id;
    let uploads = async || s3.list_multipart_uploads().bucket(bucket).send().await;
    let cutoff = uploads().await?.uploads().iter().filter_map(MultipartUpload::initiated).map(DateTime::secs).max();
    let mut last_part = cutoff;
    while last_part <= cutoff {
        s3.upload_part().bucket(bucket).key(&live).set_upload_id(upload.clone()).part_number(1).body(ByteStream::from_static(b"part")).send().await?;
        let parts = s3.list_parts().bucket(bucket).key(&live).set_upload_id(upload.clone()).send().await?;
        last_part = parts.parts().iter().filter_map(Part::last_modified).map(DateTime::secs).max();
    }
    repository.discard_unfinished(&orders, |_, last| Some(last.as_second()) <= cutoff, NonZero::<usize>::MIN).await?;
    let left = uploads().await?;
    assert_eq!(left.uploads().iter().filter_map(MultipartUpload::key).collect::<Vec<_>>(), [live.as_str()], "only the active upload survives cleanup");
    Ok(())
}

#[tokio::test]
async fn restore_reopens_the_held_version_after_replacement_and_a_delete_marker() -> Result<(), Box<dyn Error>> {
    let (archives, _) = create_lockable_bucket().await?;
    let repository = Repository::new(archives.clone(), "versions/".to_owned(), FORMAT);
    let (orders, id, original) = (subject("orders"), Uuid::new_v4(), contents(17 * 1024 * 1024));
    let source = file(&original)?;
    let retain_until = Some(Timestamp::now() + Duration::from_hours(24));
    let held = repository.save(Capture { retain_until, ..capture(&orders, id, source.path()) }).await?;
    let (s3, bucket, key) = (archives.storage.s3(), &archives.bucket, repository.key(&orders, id));
    let metadata = s3.head_object().bucket(bucket).key(&key).send().await?;
    assert_eq!(held.version.as_deref(), Some(metadata.version_id().ok_or("held archive version")?));
    let replacement = s3.put_object().bucket(bucket).key(&key).body(ByteStream::from_static(b"replacement")).send().await?;
    assert_ne!(replacement.version_id(), held.version.as_deref());
    assert!(opened(&repository, &held).await? == original, "restored the version under a replacement");
    let removed = s3.delete_object().bucket(bucket).key(&key).send().await?;
    assert_eq!(removed.delete_marker(), Some(true));
    let (versions, unread) = repository.versions(Some(&orders), NonZero::<usize>::MIN).await?;
    assert_matches!(unread.as_slice(), [Unread { defect: Defect::Field { field: "content-type", version, .. }, .. }] if version.as_deref() == replacement.version_id(), "replacement of {id}");
    let [described] = versions.as_array::<1>().ok_or_else(|| format!("expected one recoverable version of {id}, found {versions:?}"))?;
    assert_eq!((described.version.as_deref(), described.bytes), (held.version.as_deref(), original.len() as u64));
    assert!(opened(&repository, described).await? == original, "restored the version under a delete marker");
    assert_matches!(repository.remove(&orders, id, held.version.as_deref()).await, Err(error) if matches!(error.refusal(), Some(Refusal::State(_))), "the hidden archive keeps its hold");
    Ok(())
}

#[tokio::test]
async fn concurrent_saves_preserve_the_first_capture_and_retries_only_extend_locks() -> Result<(), Box<dyn Error>> {
    let (archives, _) = create_lockable_bucket().await?;
    an_archive_keeps_its_first_contents("sequence/", archives.clone()).await?;

    let repository = Repository::new(archives, "race/".to_owned(), FORMAT);
    let orders = subject("orders");
    for length in [9, 17 * 1024 * 1024] {
        let (id, short, long) = (Uuid::new_v4(), contents(length), contents(length + 1));
        let [left, right] = [file(&short)?, file(&long)?];
        let outcomes = tokio::join!(repository.save(capture(&orders, id, left.path())), repository.save(capture(&orders, id, right.path())));
        let (reported, sent) = match outcomes {
            (Ok(saved), Err(RepositoryError::Conflict { .. })) => Ok((saved, short)),
            (Err(RepositoryError::Conflict { .. }), Ok(saved)) => Ok((saved, long)),
            outcome => Err(format!("concurrent saves for {id} returned {outcome:?}")),
        }?;
        assert!(opened(&repository, &reported).await? == sent, "stored bytes differ from the successful save for {id}");
    }

    let instant = |seconds: i64| Timestamp::from_second(Timestamp::now().as_second() + seconds);
    let (id, source, one) = (Uuid::new_v4(), file(b"archive")?, NonZero::<usize>::MIN);
    let [week, month] = [instant(7 * 86_400)?, instant(30 * 86_400)?];
    for (retain_until, held) in [(None, None), (Some(month), Some(Hold::Until(month))), (Some(week), Some(Hold::Until(month)))] {
        repository.save(Capture { retain_until, ..capture(&orders, id, source.path()) }).await?;
        assert_eq!(repository.find(&orders, id).await?.and_then(|archive| archive.hold), held, "the lock after a save until {retain_until:?}");
    }

    let newest = repository.save(Capture { captured: instant(0)?, ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    let soon = instant(3)?;
    repository.save(Capture { retain_until: Some(soon), ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    let retain = async || repository.retain(&newest, Duration::ZERO, one).await.map(|(removed, _)| removed.len());
    let mut removed = 0;
    while Timestamp::now() <= soon {
        removed += retain().await?;
    }
    assert_eq!(removed + retain().await?, 3, "two unlocked archives and one expired lock");
    let (kept, _) = repository.list(Some(&orders), one).await?;
    let [latest, locked]: [_; 2] = kept.try_into().map_err(|unexpected| format!("unexpected retained archives {unexpected:?}"))?;
    assert_eq!([latest.id, locked.id], [newest.id, id], "retention preserves the newest and locked archives");
    let remove = async |archive: &Archive| repository.remove(&orders, archive.id, archive.version.as_deref()).await;
    assert!(remove(&latest).await?.is_none());
    assert_matches!(remove(&locked).await, Err(error) if matches!(error.refusal(), Some(Refusal::State(_))), "active lock on {id}");
    Ok(())
}
