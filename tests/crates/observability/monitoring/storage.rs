use core::assert_matches;
use core::error::Error;
use std::io;

use jiff::Timestamp;
use tempfile::TempDir;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::storage::StoreError;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_alert_change_queues_one_notification_until_it_is_acknowledged() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("checks.sqlite");
    let at = Timestamp::from_second(24)?;
    let alert = "cart/availability";
    assert_matches!(MonitoringStore::open_read_only(&path).await?.pending_notification(alert).await?, None);
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent store created files");

    let writer = MonitoringStore::open(&path).await?;
    let reader = MonitoringStore::open_read_only(&path).await?;
    let payload = r#"{"status":"firing"}"#;
    writer.record_alert(alert, at, true, payload).await?;
    writer.record_alert(alert, Timestamp::from_second(25)?, true, r#"{"status":"still firing"}"#).await?;
    let notification = reader.pending_notification(alert).await?.ok_or_else(|| io::Error::other("committed notification missing from reader"))?;
    assert_eq!(notification.payload, payload);
    assert_matches!(reader.record_alert(alert, Timestamp::from_second(26)?, false, r#"{"status":"resolved"}"#).await, Err(StoreError::ReadOnly));
    assert_matches!(reader.acknowledge_notification(notification.sequence).await, Err(StoreError::ReadOnly));
    assert_matches!(reader.pending_notification(alert).await?, Some(pending) if pending.sequence == notification.sequence && pending.delivery == notification.delivery && pending.payload == payload);
    writer.acknowledge_notification(notification.sequence).await?;
    assert_matches!(reader.pending_notification(alert).await?, None);
    Ok(())
}
