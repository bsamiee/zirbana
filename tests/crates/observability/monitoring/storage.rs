use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;

use jiff::Timestamp;
use tempfile::TempDir;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertIdentity};
use zirbana_monitoring::storage::StoreError;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_alert_change_queues_one_notification_until_it_is_acknowledged() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("checks.sqlite");
    let identity = AlertIdentity { rule: "availability".to_owned(), subject: BTreeMap::from([("name".to_owned(), "cart".to_owned())]) };
    let alert = |firing: bool, evidence: &'static str| [Alert { identity: identity.clone(), firing: Some(firing), evidence }];
    assert_matches!(MonitoringStore::open_read_only(&path).await?.pending(None).await?.as_slice(), []);
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent store created files");

    let writer = MonitoringStore::open(&path).await?;
    let reader = MonitoringStore::open_read_only(&path).await?;
    writer.record_alerts(alert(true, "first"), &["oncall"], Timestamp::from_second(24)?).await?;
    writer.record_alerts(alert(true, "still firing"), &["oncall"], Timestamp::from_second(25)?).await?;
    let pending = reader.pending(Some("oncall")).await?;
    let [notification] = pending.as_slice() else { return Err(format!("expected one committed notification, found {pending:?}").into()) };
    assert_eq!((&notification.item.alert, notification.item.firing, &notification.item.evidence), (&identity, true, &"first".into()));
    assert_matches!(reader.record_alerts(alert(false, "resolved"), &["oncall"], Timestamp::from_second(26)?).await, Err(StoreError::ReadOnly));
    assert_matches!(reader.acknowledge(notification).await, Err(StoreError::ReadOnly));
    assert_eq!(reader.pending(None).await?, pending);
    writer.acknowledge(notification).await?;
    assert_matches!(reader.pending(None).await?.as_slice(), []);
    Ok(())
}
