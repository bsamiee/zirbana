use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{MultipartUpload, Object, Part};
use aws_sdk_s3::{Client, config::retry::RetryConfig};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::Provider;
use zirbana_backup::{Archive, Capture, Defect, Extent, Hold, Objects, Repository, RepositoryError, Store, Unread, Versions};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, read, subject};
use zirbana_docker_tests::{Service, azurite};
use zirbana_faults::{Fault, Line, sweep, wire};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "archives";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn create_lockable_bucket() -> Result<(Client, impl Fn(&Arc<Line>, RetryConfig) -> Client), Box<dyn Error>> {
    let (login, secret) = ("administrator", "administrator-secret");
    let endpoint = Service::seaweedfs(login, secret)?.url();
    let connect = move |line: &Arc<Line>, retries: RetryConfig| {
        let config = Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), line))
            .region(Region::from_static("us-east-1"))
            .endpoint_url(endpoint.as_str())
            .credentials_provider(Credentials::new(login, secret, None, None, "case"))
            .retry_config(retries)
            .force_path_style(true);
        Client::from_conf(config.build())
    };
    let s3 = connect(&Arc::new(Line::intact()), RetryConfig::standard());
    s3.create_bucket().bucket(BUCKET).object_lock_enabled_for_bucket(true).send().await?;
    Ok((s3, connect))
}

fn archives(s3: Client) -> Store { Store::s3(s3.into(), BUCKET.to_owned()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn interrupted_backups_preserve_archives_and_active_uploads() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket().await?;
    let large = contents(1 << 16).repeat(17 * 16 + 1);
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        sweep(fault, 4, async |line| {
            a_cut_backup_keeps_what_it_reports(
                line,
                &format!("{}/", Uuid::new_v4()),
                archives(connect(&Arc::new(Line::intact()), RetryConfig::standard())),
                archives(connect(line, RetryConfig::disabled())),
                &large,
            )
            .await
        })
        .await?;
    }

    let (repository, orders) = (Repository::new(archives(s3.clone()), "open/".to_owned()), subject("orders"));
    let [idle, live] = [1, 2].map(|id| repository.key(&orders, Uuid::from_u128(id)));
    s3.create_multipart_upload().bucket(BUCKET).key(idle).send().await?;
    let upload = s3.create_multipart_upload().bucket(BUCKET).key(&live).send().await?.upload_id;
    let uploads = async || s3.list_multipart_uploads().bucket(BUCKET).send().await;
    let cutoff = uploads().await?.uploads().iter().filter_map(MultipartUpload::initiated).map(DateTime::secs).max();
    let mut last_part = cutoff;
    while last_part <= cutoff {
        s3.upload_part().bucket(BUCKET).key(&live).set_upload_id(upload.clone()).part_number(1).body(ByteStream::from_static(b"part")).send().await?;
        let parts = s3.list_parts().bucket(BUCKET).key(&live).set_upload_id(upload.clone()).send().await?;
        last_part = parts.parts().iter().filter_map(Part::last_modified).map(DateTime::secs).max();
    }
    repository.discard_unfinished(&orders, |_, last| Some(last.as_second()) <= cutoff, NonZero::<usize>::MIN).await?;
    assert_eq!(uploads().await?.uploads().iter().filter_map(MultipartUpload::key).collect::<Vec<_>>(), [live.as_str()], "only the active upload survives cleanup");
    Ok(())
}

#[tokio::test]
async fn azure_keeps_archives() -> Result<(), Box<dyn Error>> {
    let store = Store::objects(Objects { client: azurite(BUCKET).await?, provider: Provider::Azure, part_bytes: const { NonZero::new(1 << 16).unwrap() } });
    an_archive_keeps_its_first_contents("first/", store.clone()).await?;
    Ok(a_cut_backup_keeps_what_it_reports(&Line::intact(), "kept/", store.clone(), store, &contents(200_000)).await?)
}

#[tokio::test]
async fn an_id_takes_a_new_version_while_the_deletion_of_its_former_one_is_open() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket().await?;
    let (repository, orders, id, source) = (Repository::new(archives(s3.clone()), "reused/".to_owned()), subject("orders"), Uuid::new_v4(), file(b"archive")?);
    let former = repository.save(capture(&orders, id, source.path())).await?;
    let line = Arc::new(Line::new(Fault::KilledAfter, 1));
    let interrupted = Repository::new(archives(connect(&line, RetryConfig::disabled())), "reused/".to_owned());
    assert_matches!(line.until_killed(interrupted.remove(&orders, id, former.version.as_deref())).await, None, "the deletion lost its reply");
    let saved = repository.save(capture(&orders, id, source.path())).await?;
    assert_ne!(saved.version, former.version);
    let request = Uuid::new_v4();
    repository.reserve(&saved, request, Extent::Archive).await?;
    repository.release(&orders, request).await?;
    repository.remove(&orders, id, former.version.as_deref()).await?;
    assert_matches!(repository.prune(&orders, Duration::ZERO, NonZero::<usize>::MIN).await?.failures.as_slice(), []);
    let current = s3.list_objects_v2().bucket(BUCKET).prefix("reused/").send().await?;
    assert_eq!(current.contents().iter().filter_map(Object::key).collect::<Vec<_>>(), [repository.key(&orders, id)], "the repeated deletion closed the interrupted one");
    Ok(())
}

#[tokio::test]
async fn restore_reopens_the_locked_version_after_replacement_and_a_delete_marker() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket().await?;
    let repository = Repository::new(archives(s3.clone()), "versions/".to_owned());
    let (orders, id, original) = (subject("orders"), Uuid::new_v4(), contents(17 * 1024 * 1024));
    let source = file(&original)?;
    let retain_until = Some(Timestamp::now() + Duration::from_hours(24));
    let locked = repository.save(Capture { retain_until, ..capture(&orders, id, source.path()) }).await?;
    let key = repository.key(&orders, id);
    let metadata = s3.head_object().bucket(BUCKET).key(&key).send().await?;
    assert_eq!(locked.version.as_deref(), Some(metadata.version_id().ok_or("locked archive version")?));
    let replacement = s3.put_object().bucket(BUCKET).key(&key).body(ByteStream::from_static(b"replacement")).send().await?;
    assert_ne!(replacement.version_id(), locked.version.as_deref());
    assert!(read(&repository, &locked).await? == original, "restored the version under a replacement");
    let removed = s3.delete_object().bucket(BUCKET).key(&key).send().await?;
    assert_eq!(removed.delete_marker(), Some(true));
    let versions = repository.list(Some(&orders), Versions::All, NonZero::<usize>::MIN).await?;
    assert_matches!(versions.unread.as_slice(), [Unread { version, defect: Defect::Malformed { .. }, .. }] if version.as_deref() == replacement.version_id(), "replacement of {id}");
    let [described] = versions.archives.as_array::<1>().ok_or_else(|| format!("expected one recoverable version of {id}, found {versions:?}"))?;
    assert_eq!((described.version.as_deref(), described.bytes), (locked.version.as_deref(), original.len() as u64));
    assert!(read(&repository, described).await? == original, "restored the version under a delete marker");
    assert_matches!(repository.remove(&orders, id, locked.version.as_deref()).await, Err(RepositoryError::Held { .. }), "the hidden archive keeps its lock");
    Ok(())
}

#[tokio::test]
async fn concurrent_saves_preserve_the_first_capture_and_retries_only_extend_locks() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket().await?;
    an_archive_keeps_its_first_contents("sequence/", archives(connect(&Arc::new(Line::intact()), RetryConfig::standard()))).await?;

    let (repository, orders) = (Repository::new(archives(s3), "race/".to_owned()), subject("orders"));
    for length in [9, 17 * 1024 * 1024] {
        let (id, short, long) = (Uuid::new_v4(), contents(length), contents(length + 1));
        let [left, right] = [file(&short)?, file(&long)?];
        let outcomes = tokio::join!(repository.save(capture(&orders, id, left.path())), repository.save(capture(&orders, id, right.path())));
        let (reported, sent) = match outcomes {
            (Ok(saved), Err(RepositoryError::Conflict { .. })) => Ok((saved, short)),
            (Err(RepositoryError::Conflict { .. }), Ok(saved)) => Ok((saved, long)),
            outcome => Err(format!("concurrent saves for {id} returned {outcome:?}")),
        }?;
        assert!(read(&repository, &reported).await? == sent, "stored bytes differ from the successful save for {id}");
    }

    let instant = |seconds: i64| Timestamp::from_second(Timestamp::now().as_second() + seconds);
    let (id, source, one) = (Uuid::new_v4(), file(b"archive")?, NonZero::<usize>::MIN);
    let [week, month] = [instant(7 * 86_400)?, instant(30 * 86_400)?];
    for (retain_until, hold) in [(None, None), (Some(month), Some(Hold::Until(month))), (Some(week), Some(Hold::Until(month)))] {
        repository.save(Capture { retain_until, ..capture(&orders, id, source.path()) }).await?;
        assert_eq!(repository.find(&orders, id, None).await?.and_then(|archive| archive.hold), hold, "the lock after a save until {retain_until:?}");
    }

    let newest = repository.save(Capture { captured: instant(0)?, ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    let soon = instant(3)?;
    repository.save(Capture { retain_until: Some(soon), ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    let prune = async || repository.prune(&orders, Duration::ZERO, one).await.map(|pruned| pruned.archives.len());
    let mut deleted = 0;
    while Timestamp::now() <= soon {
        deleted += prune().await?;
    }
    assert_eq!(deleted + prune().await?, 3, "two unlocked archives and one expired lock");
    let current = repository.list(Some(&orders), Versions::Current, one).await?;
    let [latest, locked]: [_; 2] = current.archives.try_into().map_err(|unexpected| format!("unexpected retained archives {unexpected:?}"))?;
    assert_eq!([latest.id, locked.id], [newest.id, id], "retention preserves the newest and locked archives");
    let remove = async |archive: &Archive| repository.remove(&orders, archive.id, archive.version.as_deref()).await;
    remove(&latest).await?;
    assert_matches!(remove(&locked).await, Err(RepositoryError::Held { hold: Hold::Until(end), .. }) if end == month, "active lock on {id}");
    Ok(())
}
