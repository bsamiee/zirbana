use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use jiff::Timestamp;
use reqwest::StatusCode;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use zirbana_monitoring::alerts::{Alert, AlertIdentity};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{Answer, Check, Failure, ProbeIdentity};
use zirbana_monitoring::storage::{StoreError, Webhook, WebhookError};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};

// --- [VALUES] --------------------------------------------------------------------------

const BUDGET: Duration = Duration::from_secs(8);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_alert_change_queues_one_notification_until_it_is_acknowledged() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("checks.sqlite");
    let [writer, reader] = [(); 2].map(|()| MonitoringStore::new(&path));
    let identity = AlertIdentity { rule: "availability".to_owned(), subject: BTreeMap::from([("name".to_owned(), "cart".to_owned())]) };
    let alert = |firing: bool, evidence: &'static str| [Alert { identity: identity.clone(), firing: Some(firing), evidence }];
    assert_matches!(reader.pending(None).await?.as_slice(), []);
    assert_matches!(fs_err::read_dir(directory.path())?.next(), None, "reading an absent store created files");

    writer.record_alerts("shop", &["availability"], alert(true, "first"), &["oncall"], Timestamp::from_second(24)?).await?;
    writer.record_alerts("shop", &["availability"], alert(true, "still firing"), &["oncall"], Timestamp::from_second(25)?).await?;
    let pending = reader.pending(Some("oncall")).await?;
    let [notification] = pending.as_slice() else { return Err(format!("expected one committed notification, found {pending:?}").into()) };
    assert_eq!((&notification.item.alert, notification.item.firing, &notification.item.evidence), (&identity, true, &"first".into()));
    assert_eq!(reader.pending(None).await?, pending);
    writer.acknowledge(notification).await?;
    assert_matches!(reader.pending(None).await?.as_slice(), []);
    Ok(())
}

#[tokio::test]
async fn an_acknowledged_recovery_settles_the_firing_notification_before_it() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = MonitoringStore::new(&directory.path().join("checks.sqlite"));
    let [cart, mail] = ["cart", "mail"].map(|name| AlertIdentity { rule: "availability".to_owned(), subject: BTreeMap::from([("name".to_owned(), name.to_owned())]) });
    let alert = |identity: &AlertIdentity, firing| Alert { identity: identity.clone(), firing: Some(firing), evidence: () };
    store.record_alerts("shop", &["availability"], [alert(&cart, true), alert(&mail, true)], &["oncall"], Timestamp::from_second(24)?).await?;
    store.record_alerts("shop", &["availability"], [alert(&cart, false)], &["oncall"], Timestamp::from_second(25)?).await?;
    let pending = store.pending(Some("oncall")).await?;
    let recovery = pending.iter().find(|notification| !notification.item.firing).ok_or("a recovery")?;
    store.acknowledge(recovery).await?;
    store.record_alerts("shop", &["availability"], [alert(&cart, false), alert(&mail, true)], &["oncall"], Timestamp::from_second(26)?).await?;
    let left = store.pending(None).await?.into_iter().map(|notification| (notification.item.alert, notification.item.firing)).collect::<Vec<_>>();
    assert_eq!(left, [(mail, true)], "the receiver that knows of the recovery hears nothing more of that alert");
    Ok(())
}

#[tokio::test]
async fn an_alert_ends_when_its_rule_leaves_the_definition_and_waits_while_the_rule_is_stated() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = MonitoringStore::new(&directory.path().join("checks.sqlite"));
    let alert = |rule: &str| Alert { identity: AlertIdentity { rule: rule.to_owned(), subject: BTreeMap::new() }, firing: Some(true), evidence: () };
    store.record_alerts("shop", &["page", "ticket"], [alert("page"), alert("ticket")], &["oncall"], Timestamp::from_second(24)?).await?;
    store.record_alerts("mail", &["queue"], [alert("queue")], &["oncall"], Timestamp::from_second(25)?).await?;
    let ended = async || Ok::<_, Box<dyn Error>>(store.pending(None).await?.into_iter().filter(|held| !held.item.firing).map(|held| held.item.alert.rule).collect::<Vec<_>>());
    let nothing = || core::iter::empty::<Alert<()>>();
    store.record_alerts("shop", &["page", "ticket"], nothing(), &["oncall"], Timestamp::from_second(400_000)?).await?;
    assert_eq!(ended().await?, Vec::<String>::new(), "a stated rule without evidence leaves its alert as it was, however long ago it was evaluated");
    store.record_alerts("shop", &["page"], nothing(), &["oncall"], Timestamp::from_second(400_001)?).await?;
    assert_eq!(ended().await?, ["ticket"]);
    store.record_alerts("shop", &[], nothing(), &[], Timestamp::from_second(400_002)?).await?;
    assert_eq!(ended().await?, ["ticket", "page"], "a definition without rules ends its own alerts alone");
    Ok(())
}

#[tokio::test]
async fn an_incident_continues_in_a_file_whose_alert_table_an_earlier_release_declared() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let path = directory.path().join("checks.sqlite");
    let alert = |firing| [Alert { identity: AlertIdentity { rule: "availability".to_owned(), subject: BTreeMap::new() }, firing: Some(firing), evidence: () }];
    MonitoringStore::new(&path).record_alerts("shop", &["availability"], alert(true), &["oncall"], Timestamp::from_second(24)?).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("ALTER TABLE monitoring_alert DROP COLUMN definition").execute(&mut file).await?;
    let store = MonitoringStore::new(&path);
    assert_eq!(store.pending(None).await?.len(), 1, "the notification queued before is read");
    store.record_alerts("shop", &["availability"], alert(false), &["oncall"], Timestamp::from_second(25)?).await?;
    assert_eq!(store.pending(None).await?.iter().map(|held| held.item.firing).collect::<Vec<_>>(), [true, false]);
    Ok(())
}

#[tokio::test]
async fn a_refused_notification_withholds_the_later_ones_of_its_alert_alone() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = MonitoringStore::new(&directory.path().join("checks.sqlite"));
    let [cart, mail] = ["cart", "mail"].map(|name| AlertIdentity { rule: "availability".to_owned(), subject: BTreeMap::from([("name".to_owned(), name.to_owned())]) });
    for (at, identity, firing) in [(24, &cart, true), (25, &cart, false), (26, &mail, true)] {
        store.record_alerts("shop", &["availability"], [Alert { identity: identity.clone(), firing: Some(firing), evidence: () }], &["oncall"], Timestamp::from_second(at)?).await?;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let webhook = Webhook::new(format!("http://{}/alerts", listener.local_addr()?).parse()?, BUDGET)?;
    let answers = Arc::new(Mutex::new(vec![StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE]));
    let answer = async move || answers.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or(StatusCode::GONE);
    let _serving = JoinSet::from_iter([axum::serve(listener, Router::new().fallback(answer)).into_future()]);
    let deliveries = store.deliver("oncall", &webhook).await?;
    assert_eq!(deliveries.accepted, 1);
    assert_matches!(deliveries.failures.as_slice(), [(alert, WebhookError::Status(StatusCode::SERVICE_UNAVAILABLE))] if *alert == cart);
    assert_eq!(store.pending(None).await?.iter().map(|held| (&held.item.alert, held.item.firing)).collect::<Vec<_>>(), [(&cart, true), (&cart, false)]);

    let absent = Webhook::new("http://127.0.0.1:1/alerts".parse()?, BUDGET)?;
    store.record_alerts("shop", &["availability"], [Alert { identity: mail, firing: Some(false), evidence: () }], &["oncall"], Timestamp::from_second(27)?).await?;
    let unreachable = store.deliver("oncall", &absent).await?;
    assert_matches!(unreachable.failures.as_slice(), [(alert, WebhookError::Transport(_))] if *alert == cart, "an unreachable receiver is tried once");
    Ok(())
}

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = MonitoringStore::new(&directory.path().join("checks.sqlite"));
    store.retain(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| {
        let check = Check { probe, endpoint: "https://shop.example".to_owned(), started: Timestamp::from_second(second)?, elapsed: Duration::from_millis(8), answer: Answer::default() };
        Ok::<_, Box<dyn Error>>(store.record_check(&check).await?)
    };
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    let identity = AlertIdentity { rule: "availability".to_owned(), subject: cart.into() };
    store.record_alerts("shop", &["availability"], [Alert { identity, firing: Some(true), evidence: () }], &["oncall"], Timestamp::from_second(15)?).await?;
    record(ship, 100).await?;
    let everything = Timestamp::UNIX_EPOCH..=Timestamp::from_second(200)?;
    let held = async |probe| Ok::<_, Box<dyn Error>>(store.results(probe, everything.clone()).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((held(cart).await?, held(mail).await?, held(ship).await?), (vec![20], vec![], vec![100]));
    record(mail, 110).await?;
    assert_eq!((held(cart).await?, held(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = MonitoringStore::new(&directory.path().join("checks.sqlite"));
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = Timestamp::from_second(600)?;
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some("503")), (cart, 540, None), (mail, 420, None), (cart, 600, Some("late"))] {
        let failure = failure.map(|kind: &str| Failure { kind: kind.to_owned(), message: String::new() });
        let answer = Answer { failure, ..Answer::default() };
        store.record_check(&Check { probe, endpoint: String::new(), started: Timestamp::from_second(second)?, elapsed: Duration::ZERO, answer }).await?;
    }
    let objective = ServiceLevelObjective::new(0.5, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.met), (Availability { expected: 3, available: 1, failed: 1 }, None));

    store.retain(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, Timestamp::from_second(601)?, end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
