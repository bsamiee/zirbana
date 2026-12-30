use core::{assert_matches, error::Error, time::Duration};
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use aws_sdk_s3::{Client, config::retry::RetryConfig};
use aws_sdk_s3::{primitives::ByteStream, types::Object};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_backup::{ArchiveId, Capture, Defect, Extent, Problem, Repository, RepositoryError, Store, Unread, Versions};
use zirbana_backup_tests::{
    a_cut_backup_keeps_what_it_reports, a_lock_starts_with_the_upload_and_never_gets_shorter, an_archive_keeps_its_first_contents, capture, contents, file, prune, read, subject,
};
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, sweep, wire};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "archives";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn create_lockable_bucket() -> Result<(Client, impl Fn(&Arc<Failpoint>, RetryConfig) -> Client), Box<dyn Error>> {
    let (login, secret) = ("administrator", "administrator-secret");
    let endpoint = Service::seaweedfs(login, secret)?.url();
    let connect = move |point: &Arc<Failpoint>, retries: RetryConfig| {
        let config = Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), point))
            .region(Region::from_static("us-east-1"))
            .endpoint_url(endpoint.as_str())
            .credentials_provider(Credentials::new(login, secret, None, None, "case"))
            .retry_config(retries)
            .force_path_style(true);
        Client::from_conf(config.build())
    };
    let s3 = connect(&Failpoint::off(), RetryConfig::standard());
    s3.create_bucket().bucket(BUCKET).object_lock_enabled_for_bucket(true).send().await?;
    Ok((s3, connect))
}

fn archives(s3: Client) -> Store { Store::s3(s3.into(), BUCKET.to_owned()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_store_keeps_the_first_contents_and_the_lock_of_an_archive() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket().await?;
    an_archive_keeps_its_first_contents("sequence/", archives(s3.clone())).await?;
    a_lock_starts_with_the_upload_and_never_gets_shorter(archives(s3), b"archive").await
}

#[tokio::test]
async fn backups_that_lose_an_answer_preserve_listed_archives() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket().await?;
    let large = contents(1 << 16).repeat(17 * 16 + 1);
    for fault in [Fault::LostReply, Fault::CrashAfter] {
        sweep(fault, 4, async |point| {
            let interrupted = archives(connect(point, RetryConfig::disabled()));
            a_cut_backup_keeps_what_it_reports(point, &format!("{}/", Uuid::new_v4()), archives(s3.clone()), interrupted, &large).await
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_id_takes_a_new_version_while_the_deletion_of_its_former_one_is_open() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket().await?;
    let (repository, orders, id, source) = (Repository::new(archives(s3.clone()), "reused"), subject("orders"), Uuid::new_v4(), file(b"archive")?);
    let former = repository.save(capture(&orders, id, source.path())).await?;
    let point = Fault::CrashAfter.at(1);
    let interrupted = Repository::new(archives(connect(&point, RetryConfig::disabled())), "reused");
    assert_matches!(point.run(interrupted.remove(&orders, &ArchiveId::from(&former))).await, None, "the deletion lost its reply");
    let saved = repository.save(capture(&orders, id, source.path())).await?;
    assert_ne!(saved.version, former.version);
    let request = Uuid::new_v4();
    repository.reserve(&saved, request, Extent::Archive).await?;
    repository.release(&orders, request).await?;
    repository.remove(&orders, &ArchiveId::from(&former)).await?;
    assert_matches!(prune(&repository, &orders, Duration::ZERO).await?.findings.as_slice(), []);
    let current = s3.list_objects_v2().bucket(BUCKET).prefix("reused/").send().await?;
    assert_eq!(current.contents().iter().filter_map(Object::key).collect::<Vec<_>>(), [repository.key(&orders, id)], "the repeated deletion closed the interrupted one");
    Ok(())
}

#[tokio::test]
async fn restore_reopens_the_locked_version_after_replacement_and_a_delete_marker() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket().await?;
    let repository = Repository::new(archives(s3.clone()), "versions");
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
    let versions = repository.list(Some(&orders), Versions::All).await?;
    assert_matches!(versions.unread.as_slice(), [Unread { version, defect: Defect::Malformed { .. }, .. }] if version.as_deref() == replacement.version_id(), "replacement of {id}");
    let [described] = versions.archives.as_array::<1>().ok_or_else(|| format!("expected one recoverable version of {id}, found {versions:?}"))?;
    assert_eq!((described.version.as_deref(), described.bytes), (locked.version.as_deref(), original.len() as u64));
    assert!(read(&repository, described).await? == original, "restored the version under a delete marker");
    Ok(())
}

#[tokio::test]
async fn one_of_two_concurrent_saves_stores_its_capture() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket().await?;
    let (repository, orders) = (Repository::new(archives(s3), "race"), subject("orders"));
    for length in [9, 17 * 1024 * 1024] {
        let (id, short, long) = (Uuid::new_v4(), contents(length), contents(length + 1));
        let [left, right] = [file(&short)?, file(&long)?];
        let outcomes = tokio::join!(repository.save(capture(&orders, id, left.path())), repository.save(capture(&orders, id, right.path())));
        let (reported, sent) = match outcomes {
            (Ok(saved), Err(RepositoryError::Archive { problem: Problem::Conflict, .. })) => Ok((saved, short)),
            (Err(RepositoryError::Archive { problem: Problem::Conflict, .. }), Ok(saved)) => Ok((saved, long)),
            outcome => Err(format!("concurrent saves for {id} returned {outcome:?}")),
        }?;
        assert!(read(&repository, &reported).await? == sent, "stored bytes differ from the successful save for {id}");
    }
    Ok(())
}
