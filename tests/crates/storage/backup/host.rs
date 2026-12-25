use core::error::Error;
use core::num::NonZero;
use std::sync::Arc;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_backup::{Capture, Repository, RepositoryError, S3};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, opened, subject};
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line, sweep, wire};

// --- [FIXTURES] ------------------------------------------------------------------------

const BUCKET: &str = "archives";

fn over(endpoint: &str, line: &Arc<Line>) -> S3 {
    let config = Builder::new()
        .behavior_version(BehaviorVersion::latest())
        .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), line))
        .region(Region::from_static("us-east-1"))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new("administrator", "administrator-secret", None, None, "case"))
        .retry_config(RetryConfig::disabled())
        .force_path_style(true);
    S3 { storage: Client::from_conf(config.build()).into(), bucket: BUCKET.to_owned() }
}

async fn started() -> Result<(String, S3), Box<dyn Error>> {
    let endpoint = store(Store::Seaweedfs, "administrator", "administrator-secret")?;
    let whole = over(&endpoint, &Arc::new(Line::intact()));
    whole.storage.s3().create_bucket().bucket(BUCKET).object_lock_enabled_for_bucket(true).send().await?;
    Ok((endpoint, whole))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_backup_cut_at_any_request_keeps_what_it_reports_and_leaves_no_parts() -> Result<(), Box<dyn Error>> {
    let (endpoint, whole) = started().await?;
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        sweep(fault, 4, async |line| a_cut_backup_keeps_what_it_reports(line, &format!("{}/", Uuid::new_v4()), Arc::new(whole.clone()), Arc::new(over(&endpoint, line))).await).await?;
    }
    let left = whole.storage.s3().list_multipart_uploads().bucket(BUCKET).send().await?;
    assert_eq!(left.uploads(), [], "parts of interrupted uploads stay behind");
    Ok(())
}

#[tokio::test]
async fn an_id_stands_for_its_first_contents_and_takes_a_later_lock() -> Result<(), Box<dyn Error>> {
    let (_, whole) = started().await?;
    an_archive_keeps_its_first_contents("sequence/", Arc::new(whole.clone())).await?;

    let repository = Repository::new(Arc::new(whole.clone()), "race/".to_owned(), FORMAT);
    let orders = subject("orders");
    for length in [9, 17 * 1024 * 1024] {
        let (id, pair) = (Uuid::new_v4(), [contents(length), contents(length + 1)]);
        let [left, right] = [file(&pair[0])?, file(&pair[1])?];
        let saves = tokio::join!(repository.save(capture(&orders, id, left.path())), repository.save(capture(&orders, id, right.path())));
        let (reported, sent) = match &saves {
            (Ok(reported), Err(RepositoryError::Conflict { .. })) => (reported, &pair[0]),
            (Err(RepositoryError::Conflict { .. }), Ok(reported)) => (reported, &pair[1]),
            _ => return Err(format!("two saves of {length} bytes at once gave {saves:?}").into()),
        };
        assert!(opened(&repository, reported).await? == *sent, "the archive is not the one that was reported");
    }

    let (id, source, now) = (Uuid::new_v4(), file(b"archive")?, Timestamp::now());
    let mut locked = Vec::new();
    for days in [None, Some(30), Some(7)] {
        let retain_until = days.map(|days| now.checked_add(SignedDuration::from_hours(24 * days))).transpose()?;
        repository.save(Capture { retain_until, ..capture(&orders, id, source.path()) }).await?;
        let held = whole.storage.head_object(BUCKET, &repository.key(&orders, id)).await?.and_then(|held| held.object_lock_retain_until_date);
        locked.push(held.map(|until| (until.secs() - now.as_second() + 60) / 86_400));
    }
    assert_eq!(locked, [None, Some(30), Some(30)], "days the archive is locked after each save");

    let newest = repository.save(Capture { captured: now, ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    let removed = repository.retain(&orders, NonZero::<usize>::MIN, NonZero::<usize>::MIN).await?;
    assert_eq!(removed.len(), 2, "both archives without a lock go");
    let kept = repository.list(Some(&orders), NonZero::<usize>::MIN).await?.into_iter().map(|archive| archive.id).collect::<Vec<_>>();
    assert_eq!(kept, [newest.id, id], "the locked archive outlives its turn");
    Ok(())
}
