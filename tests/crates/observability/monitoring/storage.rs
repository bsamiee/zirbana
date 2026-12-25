use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::http::HeaderMap;
use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::{select, subsequence};
use reqwest::StatusCode;
use rstest::rstest;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use zirbana_faults::ran;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, Bound, ThresholdRule};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{self, Answer, Check, ProbeIdentity};
use zirbana_monitoring::storage::{Definition, Notification, StoreError, Webhook, WebhookError};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::metrics::Instrument;
use zirbana_telemetry::storage::{Sample, StoredSeries};

use crate::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const BUDGET: Duration = Duration::from_secs(8);
const RECEIVERS: [&str; 2] = ["oncall", "archive"];
const SHOP: Definition<'static> = Definition { name: "shop", rules: &["availability"], destinations: &["oncall"] };

fn checks() -> io::Result<(TempDir, MonitoringStore)> {
    let folder = TempDir::new()?;
    let store = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    Ok((folder, store))
}

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn identity(rule: &str, name: &str) -> AlertIdentity { AlertIdentity { rule: rule.to_owned(), subject: BTreeMap::from([("name".to_owned(), name.to_owned())]) } }

fn alert(name: &str, firing: Option<bool>) -> Alert<()> { Alert { identity: identity("availability", name), firing, evidence: () } }

async fn owed(store: &MonitoringStore, destination: Option<&str>) -> Result<Vec<(AlertIdentity, bool)>, StoreError> {
    Ok(store.pending(destination).await?.into_iter().map(|held| (held.item.alert, held.item.firing)).collect())
}

#[derive(Debug, Default)]
struct Arrived {
    answer: StatusCode,
    reason: String,
    agents: Vec<String>,
    notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Default)]
struct Receiver(Arc<Mutex<Arrived>>);

impl Receiver {
    fn held(&self) -> MutexGuard<'_, Arrived> { self.0.lock() }

    fn answers(&self, answer: StatusCode) { self.held().answer = answer; }

    fn arrived(&self) -> Vec<Notification> { core::mem::take(&mut self.held().notifications) }

    async fn served(&self) -> Result<(Webhook, JoinSet<io::Result<()>>), Failure> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let webhook = Webhook::new(format!("http://{}/alerts", listener.local_addr()?).parse()?, BUDGET)?;
        let receiver = self.clone();
        let answer = async move |headers: HeaderMap, body: Bytes| {
            let mut held = receiver.held();
            held.agents.extend(headers.get("user-agent").and_then(|agent| agent.to_str().ok()).map(str::to_owned));
            held.notifications.extend(Notification::deserialize(&mut Deserializer::from_slice(&body)));
            (held.answer, held.reason.clone())
        };
        Ok((webhook, JoinSet::from_iter([axum::serve(listener, Router::new().fallback(answer)).into_future()])))
    }
}

// --- [MODEL] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Evaluate { firing: Option<bool>, rules: Vec<&'static str>, destinations: Vec<&'static str>, after: i64 },
    Deliver(&'static str, StatusCode),
}

#[derive(Debug, Default)]
struct View {
    is_named: bool,
    firing: bool,
    told: bool,
    owed: Vec<bool>,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let firing = select(vec![Some(true), Some(false), None]);
    let rules = prop_oneof![5 => Just(vec!["availability"]), 1 => Just(Vec::new())];
    let evaluate = (firing, rules, subsequence(RECEIVERS.to_vec(), 0..=2), select(vec![1, 60, 3 * 24 * 60 * 60]));
    let evaluate = evaluate.prop_map(|(state, stated, destinations, after)| Step::Evaluate { firing: state.filter(|_| !stated.is_empty()), rules: stated, destinations, after });
    let deliver = (select(RECEIVERS.to_vec()), select(vec![StatusCode::OK, StatusCode::BAD_REQUEST, StatusCode::SERVICE_UNAVAILABLE]));
    vec(prop_oneof![3 => evaluate, 2 => deliver.prop_map(|(receiver, answer)| Step::Deliver(receiver, answer))], 1..20)
}

#[property_test(config = ProptestConfig { cases: ProptestConfig::default().cases / 4, ..ProptestConfig::default() })]
fn a_receiver_sees_the_alert_as_it_is_after_each_delivery(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let ((_folder, store), receiver) = (checks()?, Receiver::default());
        let (webhook, _serving) = receiver.served().await?;
        let (mut now, mut is_firing) = (0, false);
        let mut views = RECEIVERS.map(|name| (name, View::default()));
        for step in &steps {
            match step {
                Step::Evaluate { firing, rules, destinations, after } => {
                    now += after;
                    let stated = Definition { rules, destinations, ..SHOP };
                    store.record_alerts(&stated, firing.map(|firing| alert("cart", Some(firing))), at(now)).await?;
                    is_firing = !rules.is_empty() && firing.unwrap_or(is_firing);
                    for (name, view) in &mut views {
                        view.is_named = destinations.contains(name);
                        if view.told != is_firing && (view.is_named || view.told) {
                            view.told = is_firing;
                            view.owed.push(is_firing);
                        }
                    }
                }
                Step::Deliver(name, answer) => {
                    receiver.answers(*answer);
                    let deliveries = store.deliver(name, &webhook).await?;
                    let arrived = receiver.arrived().into_iter().map(|held| held.firing).collect::<Vec<_>>();
                    let outcome = (usize::try_from(deliveries.accepted)?, deliveries.refused.len(), deliveries.failures.len());
                    for (_, view) in views.iter_mut().filter(|(held, _)| held == name) {
                        let count = view.owed.len();
                        match *answer {
                            StatusCode::OK => {
                                assert_eq!((outcome, &arrived), ((count, 0, 0), &view.owed), "{name} is sent what it is owed, oldest first");
                                view.firing = arrived.last().copied().unwrap_or(view.firing);
                                view.owed.clear();
                            }
                            StatusCode::BAD_REQUEST => {
                                assert_eq!((outcome, &arrived), ((0, count, 0), &view.owed), "{name} refuses each notification once");
                                view.firing = view.told;
                                view.owed.clear();
                            }
                            _ => assert_eq!((outcome, arrived.len()), ((0, 0, count.min(1)), count.min(1)), "{name} is away and tried once"),
                        }
                        if *answer != StatusCode::SERVICE_UNAVAILABLE && (view.is_named || !is_firing) {
                            assert_eq!(view.firing, is_firing, "{name} after {step:?}");
                        }
                    }
                }
            }
            for (name, view) in &views {
                assert_eq!(owed(&store, Some(name)).await?.into_iter().map(|(_, firing)| firing).collect::<Vec<_>>(), view.owed, "{name} after {step:?}");
            }
        }
        Ok(())
    })?;
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_it_returns() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    let stated = Definition { name: "shop", rules: &["silent"], destinations: &["oncall"] };
    let rule = ThresholdRule { name: "silent".to_owned(), bound: Bound::Absent, held: Duration::from_hours(6) };
    let hour = |hour: i64| at(3_600 * hour);
    let series = |sampled: i64| StoredSeries {
        name: "jobs".to_owned(),
        unit: "{job}".to_owned(),
        instrument: Instrument::Gauge,
        resource: BTreeMap::from([("service.name".to_owned(), "mail".into())]),
        attributes: BTreeMap::new(),
        samples: vec![Sample { at: hour(sampled), value: Some(3.0), rate: None }],
    };
    let mut firing = Vec::new();
    for now in 0..=56 {
        let window = [0, 56].into_iter().filter(|sampled| (now - 5..=now).contains(sampled)).map(series).collect::<Vec<_>>();
        let alerts = store.evaluate_series(&stated, &rule, &window, |sample| sample.value, hour(now)).await?;
        let other = store.evaluate_series(&Definition { name: "mail", ..stated }, &rule, &[], |sample| sample.value, hour(now)).await?;
        assert_eq!(other, [], "another definition knows nothing of the subjects of this one");
        assert_matches!(alerts.as_slice(), [alert] if alert.identity.subject.get("metric").is_some_and(|name| name == "jobs"), "hour {now}");
        firing.extend(alerts.iter().filter(|alert| alert.firing == Some(true)).map(|_| now));
        store.record_alerts(&stated, alerts, hour(now)).await?;
    }
    assert_eq!(firing, (6..=55).collect::<Vec<_>>());
    assert_eq!(owed(&store, None).await?.into_iter().map(|(_, is_firing)| is_firing).collect::<Vec<_>>(), [true, false]);
    Ok(())
}

#[tokio::test]
async fn a_removed_destination_is_owed_the_end_of_what_it_was_told_alone() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    store.record_alerts(&SHOP, [alert("cart", Some(true))], at(0)).await?;
    for second in 1..=11 {
        store.record_alerts(&Definition { destinations: &["archive"], ..SHOP }, [alert("cart", Some(second % 2 == 0))], at(second)).await?;
    }
    let cart = identity("availability", "cart");
    assert_eq!(owed(&store, Some("oncall")).await?, [(cart.clone(), true), (cart, false)]);
    assert_eq!(owed(&store, Some("archive")).await?.len(), 10, "the destination that is stated hears of each of the five incidents");
    Ok(())
}

#[tokio::test]
async fn an_acknowledged_notification_settles_the_earlier_ones_of_its_alert_alone() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    store.record_alerts(&SHOP, [alert("cart", Some(true)), alert("mail", Some(true))], at(24)).await?;
    store.record_alerts(&SHOP, [alert("cart", Some(false))], at(25)).await?;
    let end = store.pending(None).await?.into_iter().find(|held| !held.item.firing).ok_or("an end")?;
    store.acknowledge(&end).await?;
    store.record_alerts(&SHOP, [alert("cart", Some(false)), alert("mail", Some(true))], at(26)).await?;
    assert_eq!(owed(&store, None).await?, [(identity("availability", "mail"), true)]);
    Ok(())
}

#[tokio::test]
async fn an_alert_ends_when_its_rule_leaves_its_own_definition() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    let raised = |rule| Alert { identity: identity(rule, "cart"), firing: Some(true), evidence: () };
    let shop = |rules| Definition { rules, ..SHOP };
    store.record_alerts(&shop(&["page", "ticket"]), [raised("page"), raised("ticket")], at(24)).await?;
    store.record_alerts(&Definition { name: "mail", ..shop(&["queue"]) }, [raised("queue")], at(25)).await?;
    let ended = async || Ok::<_, Failure>(owed(&store, None).await?.into_iter().filter(|(_, firing)| !firing).map(|(alert, _)| alert.rule).collect::<Vec<_>>());
    store.record_alerts::<()>(&shop(&["page"]), [], at(26)).await?;
    assert_eq!(ended().await?, ["ticket"]);
    store.record_alerts::<()>(&shop(&[]), [], at(27)).await?;
    assert_eq!(ended().await?, ["ticket", "page"], "a definition without rules ends its own alerts alone");
    Ok(())
}

#[tokio::test]
async fn an_incident_continues_in_a_file_whose_alert_table_an_earlier_release_declared() -> Result<(), Failure> {
    let (folder, store) = checks()?;
    let path = folder.path().join("checks.sqlite");
    assert_eq!(owed(&store, None).await?, []);
    assert!(!fs_err::exists(&path)?, "reading a store that is absent creates none");
    store.record_alerts(&SHOP, [alert("cart", Some(true))], at(24)).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("ALTER TABLE monitoring_alert DROP COLUMN definition").execute(&mut file).await?;
    let reopened = MonitoringStore::new(&path);
    let cart = identity("availability", "cart");
    assert_eq!(owed(&reopened, None).await?, [(cart.clone(), true)], "the notification queued before is read");
    reopened.record_alerts(&SHOP, [alert("cart", Some(false))], at(25)).await?;
    assert_eq!(owed(&reopened, None).await?, [(cart.clone(), true), (cart, false)]);
    Ok(())
}

#[rstest]
#[case::accepted(StatusCode::NO_CONTENT, [3, 0, 0], 0)]
#[case::malformed(StatusCode::BAD_REQUEST, [0, 3, 0], 0)]
#[case::too_large(StatusCode::PAYLOAD_TOO_LARGE, [0, 3, 0], 0)]
#[case::unprocessable(StatusCode::UNPROCESSABLE_ENTITY, [0, 3, 0], 0)]
#[case::broken_on_one_alert(StatusCode::INTERNAL_SERVER_ERROR, [0, 0, 2], 3)]
#[case::same_delivery_in_progress(StatusCode::CONFLICT, [0, 0, 2], 3)]
#[case::moved(StatusCode::TEMPORARY_REDIRECT, [0, 0, 1], 3)]
#[case::credentials(StatusCode::UNAUTHORIZED, [0, 0, 1], 3)]
#[case::path(StatusCode::NOT_FOUND, [0, 0, 1], 3)]
#[case::throttled(StatusCode::TOO_MANY_REQUESTS, [0, 0, 1], 3)]
#[case::overloaded(StatusCode::SERVICE_UNAVAILABLE, [0, 0, 1], 3)]
#[tokio::test]
async fn an_answer_settles_a_notification_or_holds_back_its_alert_or_its_receiver(#[case] answer: StatusCode, #[case] outcome: [usize; 3], #[case] left: usize) -> Result<(), Failure> {
    let ((_folder, store), receiver) = (checks()?, Receiver::default());
    store.record_alerts(&SHOP, [alert("cart", Some(true)), alert("mail", Some(true))], at(24)).await?;
    store.record_alerts(&SHOP, [alert("cart", Some(false))], at(25)).await?;
    let (webhook, _serving) = receiver.served().await?;
    receiver.answers(answer);
    let deliveries = store.deliver("oncall", &webhook).await?;
    assert_eq!([usize::try_from(deliveries.accepted)?, deliveries.refused.len(), deliveries.failures.len()], outcome, "{deliveries:?}");
    assert_eq!((receiver.arrived().len(), owed(&store, None).await?.len()), (outcome.iter().sum(), left), "requests, and what is still owed");
    Ok(())
}

#[tokio::test]
async fn a_refusal_is_reported_with_the_first_4_kib_of_its_reason() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (checks()?, Receiver::default());
    store.record_alerts(&SHOP, [alert("cart", Some(true))], at(24)).await?;
    let (webhook, _serving) = receiver.served().await?;
    receiver.answers(StatusCode::BAD_REQUEST);
    receiver.held().reason = "evidence is too deep. ".repeat(1_000);
    let refused = store.deliver("oncall", &webhook).await?.refused;
    let expected = receiver.held().reason.chars().take(4_096).collect::<String>();
    assert_matches!(refused.as_slice(), [(cart, WebhookError::Status { status: StatusCode::BAD_REQUEST, reason: Some(reason) })] if *cart == identity("availability", "cart") && reason == expected.trim());
    assert_matches!(receiver.held().agents.as_slice(), [agent] if agent.starts_with("zirbana-monitoring/"));
    Ok(())
}

#[tokio::test]
async fn an_unreachable_receiver_is_tried_once() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    store.record_alerts(&SHOP, [alert("cart", Some(true)), alert("mail", Some(true))], at(24)).await?;
    let deliveries = store.deliver("oncall", &Webhook::new("http://127.0.0.1:1/alerts".parse()?, BUDGET)?).await?;
    assert_matches!(deliveries.failures.as_slice(), [(_, WebhookError::Transport(_))]);
    assert_eq!(owed(&store, None).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    store.retain(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| {
        let check = Check { probe, endpoint: "https://shop.example".to_owned(), started: at(second), elapsed: Duration::from_millis(8), answer: Answer::default() };
        Ok::<_, Failure>(store.record_check(&check).await?)
    };
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    let identity = AlertIdentity { rule: "availability".to_owned(), subject: cart.into() };
    store.record_alerts(&SHOP, [Alert { identity, firing: Some(true), evidence: () }], at(15)).await?;
    record(ship, 100).await?;
    let everything = Timestamp::UNIX_EPOCH..at(200);
    let held = async |probe| Ok::<_, Failure>(store.results(probe, everything.clone()).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((held(cart).await?, held(mail).await?, held(ship).await?), (vec![20], vec![], vec![100]));
    record(mail, 110).await?;
    assert_eq!((held(cart).await?, held(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Failure> {
    let (_folder, store) = checks()?;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = at(600);
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some("503")), (cart, 540, None), (mail, 420, None), (cart, 600, Some("late"))] {
        let failure = failure.map(|kind: &str| probes::Failure { kind: kind.to_owned(), message: String::new() });
        let answer = Answer { failure, ..Answer::default() };
        store.record_check(&Check { probe, endpoint: String::new(), started: at(second), elapsed: Duration::ZERO, answer }).await?;
    }
    let objective = ServiceLevelObjective::new("0.5".parse()?, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.met), (Availability { expected: 3, available: 1, failed: 1 }, None));

    store.retain(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, at(601), end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
