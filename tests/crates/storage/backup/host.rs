use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, Builder, Credentials, Region};
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{MultipartUpload, Part};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::Refusal;
use zirbana_backup::{Capture, Hold, Repository, RepositoryError, S3};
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
async fn a_backup_cut_at_any_request_keeps_what_it_reports_and_no_upload_but_a_live_one() -> Result<(), Box<dyn Error>> {
    let (endpoint, whole) = started().await?;
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        sweep(fault, 4, async |line| a_cut_backup_keeps_what_it_reports(line, &format!("{}/", Uuid::new_v4()), Arc::new(whole.clone()), Arc::new(over(&endpoint, line))).await).await?;
    }

    let (s3, orders) = (whole.storage.s3(), subject("orders"));
    let repository = Repository::new(Arc::new(whole.clone()), "open/".to_owned(), FORMAT);
    let [idle, live] = [1, 2].map(|id| repository.key(&orders, Uuid::from_u128(id)));
    s3.create_multipart_upload().bucket(BUCKET).key(idle).send().await?;
    let upload = s3.create_multipart_upload().bucket(BUCKET).key(&live).send().await?.upload_id;
    let listed = async || s3.list_multipart_uploads().bucket(BUCKET).send().await;
    let begun = listed().await?.uploads().iter().filter_map(MultipartUpload::initiated).map(DateTime::secs).max();
    let mut received = begun;
    while received <= begun {
        s3.upload_part().bucket(BUCKET).key(&live).set_upload_id(upload.clone()).part_number(1).body(ByteStream::from_static(b"part")).send().await?;
        let parts = s3.list_parts().bucket(BUCKET).key(&live).set_upload_id(upload.clone()).send().await?;
        received = parts.parts().iter().filter_map(Part::last_modified).map(DateTime::secs).max();
    }
    repository.discard_unfinished(&orders, |_, last| Some(last.as_second()) <= begun, NonZero::<usize>::MIN).await?;
    let left = listed().await?;
    assert_eq!(left.uploads().iter().filter_map(MultipartUpload::key).collect::<Vec<_>>(), [live.as_str()], "interrupted uploads go, and one that still receives parts stays");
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
    let mut removed = Vec::new();
    while Timestamp::now() <= soon {
        removed.extend(repository.retain(&newest, Duration::ZERO, one).await?.0);
    }
    removed.extend(repository.retain(&newest, Duration::ZERO, one).await?.0);
    assert_eq!(removed.len(), 3, "both archives without a lock go, and the third once its lock has ended");
    let (kept, _) = repository.list(Some(&orders), one).await?;
    assert_eq!(kept.iter().map(|archive| archive.id).collect::<Vec<_>>(), [newest.id, id], "the locked archive outlives its turn");
    let mut left = Vec::new();
    for archive in &kept {
        let refused = repository.remove(&orders, archive.id, archive.version.as_deref()).await.err();
        left.push(refused.map(|refused| matches!(refused.refusal(), Some(Refusal::State(_)))));
    }
    assert_eq!(left, [None, Some(true)], "a lock is named as what keeps an archive");
    Ok(())
}
