use core::{assert_matches, error::Error, time::Duration};
use std::{io, sync::Arc};

use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use aws_sdk_s3::{Client, config::retry::RetryConfig};
use aws_sdk_s3::{primitives::ByteStream, types::Object};
use jiff::Timestamp;
use rstest::rstest;
use uuid::Uuid;
use zirbana_backup::{ArchiveId, Capture, Defect, Extent, Need, Problem, RepositoryError, Store, Unread, Versions};
use zirbana_backup_tests::{Archives, a_cut_backup_keeps_what_it_reports, a_lock_starts_with_the_upload_and_never_gets_shorter, a_store_keeps_what_a_backup_reports, contents, file, read};
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, sweep, wire};

use crate::remaining;

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "archives";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn create_lockable_bucket(start: fn(&str, &str) -> io::Result<Service>) -> Result<(Client, impl Fn(&Arc<Failpoint>, RetryConfig) -> Client), Box<dyn Error>> {
    let (login, secret) = ("administrator", "administrator-secret");
    let endpoint = start(login, secret)?.url();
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

#[rstest]
#[case::seaweedfs(Service::seaweedfs)]
#[case::rustfs(Service::rustfs)]
#[tokio::test]
async fn a_server_keeps_the_first_contents_and_the_lock_of_an_archive(#[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket(start).await?;
    a_store_keeps_what_a_backup_reports(archives(s3.clone()), b"archive").await?;
    a_lock_starts_with_the_upload_and_never_gets_shorter(archives(s3), b"archive").await
}

#[tokio::test]
async fn backups_that_lose_an_answer_preserve_listed_archives() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket(Service::seaweedfs).await?;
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
async fn a_run_ends_the_open_deletion_of_a_former_version_and_leaves_the_newer_archive_alone() -> Result<(), Box<dyn Error>> {
    let (s3, connect) = create_lockable_bucket(Service::seaweedfs).await?;
    let (orders, point, request) = (Archives::new(archives(s3.clone()))?, Fault::CrashAfter.at(1), Uuid::new_v4());
    let [former] = orders.saved([1]).await?;
    let interrupted = Archives::new(archives(connect(&point, RetryConfig::disabled())))?;
    assert_matches!(point.run(interrupted.remove(&orders.subject, &ArchiveId::from(&former))).await, None, "the deletion lost its reply");
    let [saved] = orders.saved([1]).await?;
    assert_ne!(saved.version, former.version, "a new version under the same ID");
    orders.reserve(&saved, request, Extent::Archive).await?;
    orders.release(&orders.subject, request).await?;
    let pruned = orders.expire().await?;
    assert_matches!((pruned.expired.as_slice(), pruned.findings.as_slice()), ([], []));
    assert_eq!(pruned.remaining, [remaining(&saved, Need::Recent)]);
    let current = s3.list_objects_v2().bucket(BUCKET).send().await?;
    assert_eq!(current.contents().iter().filter_map(Object::key).collect::<Vec<_>>(), [orders.key(&orders.subject, saved.id)], "no entry of the former deletion is left");
    Ok(())
}

#[tokio::test]
async fn restore_reopens_the_locked_version_after_replacement_and_a_delete_marker() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket(Service::seaweedfs).await?;
    let original = contents(17 * 1024 * 1024);
    let orders = Archives { source: file(&original)?, ..Archives::new(archives(s3.clone()))? };
    let locked = orders.save(Capture { retain_until: Some(Timestamp::now() + Duration::from_hours(24)), ..orders.capture(1) }).await?;
    let key = orders.key(&orders.subject, locked.id);
    let replacement = s3.put_object().bucket(BUCKET).key(&key).body(ByteStream::from_static(b"replacement")).send().await?;
    assert_ne!(replacement.version_id(), locked.version.as_deref());
    assert!(read(&orders, &locked).await? == original, "restored the version under a replacement");
    let removed = s3.delete_object().bucket(BUCKET).key(&key).send().await?;
    assert_eq!(removed.delete_marker(), Some(true));
    let versions = orders.list(Some(&orders.subject), Versions::All).await?;
    assert_matches!(versions.unread.as_slice(), [Unread { version, defect: Defect::Malformed { .. }, .. }] if version.as_deref() == replacement.version_id(), "the replacement");
    assert_eq!(versions.archives, core::slice::from_ref(&locked), "one recoverable version");
    assert!(read(&orders, &locked).await? == original, "restored the version under a delete marker");
    Ok(())
}

#[tokio::test]
async fn one_of_two_concurrent_saves_stores_its_capture() -> Result<(), Box<dyn Error>> {
    let (s3, _) = create_lockable_bucket(Service::seaweedfs).await?;
    for (slot, length) in [(1, 9), (2, 17 * 1024 * 1024)] {
        let (short, long) = (contents(length), contents(length + 1));
        let [left, right] = [&short, &long].try_map(|contents| Ok::<_, io::Error>(Archives { source: file(contents)?, ..Archives::new(archives(s3.clone()))? }))?;
        let (saved, sent) = match tokio::join!(left.saved([slot]), right.saved([slot])) {
            (Ok(saved), Err(RepositoryError::Archive { problem: Problem::Conflict, .. })) => Ok((saved, short)),
            (Err(RepositoryError::Archive { problem: Problem::Conflict, .. }), Ok(saved)) => Ok((saved, long)),
            outcome => Err(format!("concurrent saves of {length} bytes returned {outcome:?}")),
        }?;
        let [reported] = saved;
        assert!(read(&left, &reported).await? == sent, "stored bytes differ from the successful save of {length} bytes");
    }
    Ok(())
}
