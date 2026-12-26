use core::{assert_matches, iter, mem, num::NonZero, time::Duration};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};

use axum::{Router, body::Bytes, http::HeaderMap};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::sample::{select, subsequence};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform4, collection::vec};
use proptest::{prop_oneof, property_test, test_runner::Config};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::task::JoinSet;
use zirbana_faults::{ran, unflushed, wire::served};
use zirbana_monitoring::alerts::{Alert, AlertIdentity, Bound, Severity, ThresholdRule};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{self, Check, ProbeIdentity};
use zirbana_monitoring::storage::lifecycle::{Evaluation, EvaluationPage, Observation};
use zirbana_monitoring::storage::{DeliveryError, Destination, Notification, Receiver, StoreError};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::metrics::Instrument;
use zirbana_telemetry::storage::{Sample, StoredSeries};

use crate::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SHOP: &str = "shop";

fn open_store() -> io::Result<(TempDir, MonitoringStore)> {
    let folder = unflushed()?;
    let store = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    Ok((folder, store))
}

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn subject(name: &str) -> BTreeMap<String, String> { [("location", "external"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned())).into() }

fn alert(rule: &str, name: &str, firing: Option<bool>) -> Alert<()> { Alert { rule: rule.to_owned(), subject: subject(name), firing, evidence: () } }

fn identity(definition: &str, rule: &str, name: &str) -> AlertIdentity { AlertIdentity { definition: definition.to_owned(), rule: rule.to_owned(), subject: subject(name) } }

fn evaluation<E: serde::Serialize>(rule: &str, alerts: impl IntoIterator<Item = Alert<E>>) -> Result<Evaluation, serde_json::Error> {
    let observations = alerts.into_iter().map(|alert| Observation::from_alert(alert, Severity::Warning)).collect::<Result<_, _>>()?;
    Ok(Evaluation { rules: [rule.to_owned()].into(), observations, ..Evaluation::default() })
}

async fn pending(store: &MonitoringStore, definition: &str) -> Result<Vec<bool>, StoreError> {
    Ok(store.delivery_status(definition, None).await?.into_iter().filter(|held| held.retry_at.is_some()).map(|held| held.firing).collect())
}

#[derive(Debug, Default)]
struct ReceiverState {
    answer: StatusCode,
    reason: String,
    keys: Vec<String>,
    notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Default)]
struct Inbox(Arc<Mutex<ReceiverState>>);

impl Inbox {
    fn state(&self) -> MutexGuard<'_, ReceiverState> { self.0.lock() }

    async fn served(&self) -> Result<([Destination<'static>; 2], JoinSet<io::Result<()>>), Failure> {
        let inbox = self.clone();
        let answer = async move |headers: HeaderMap, body: Bytes| {
            let mut held = inbox.state();
            held.keys.extend(headers.get("idempotency-key").and_then(|key| key.to_str().ok()).map(str::to_owned));
            held.notifications.extend(Notification::deserialize(&mut Deserializer::from_slice(&body)));
            (held.answer, held.reason.clone())
        };
        let (endpoint, serving) = served(Router::new().fallback(answer)).await?;
        let destination = |name| {
            let receiver = Receiver::webhook(format!("{endpoint}/{name}").parse()?, HeaderMap::new(), REQUEST_TIMEOUT)?;
            Ok::<_, Failure>(Destination { name, receiver, .. })
        };
        Ok(([destination("oncall")?, destination("archive")?], serving))
    }
}

const ALERTS: [(&str, &str, &str); 4] = [("mail", "page", "cart"), ("shop", "page", "blog"), ("shop", "page", "cart"), ("shop", "ticket", "cart")];

#[derive(Debug, Clone)]
enum Step {
    Evaluate { definition: &'static str, left: Vec<&'static str>, firing: [Option<bool>; 4], destinations: usize, after: i64 },
    End { definition: &'static str, name: &'static str, after: i64 },
    Deliver { definition: &'static str, destination: usize },
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let leaving = prop_oneof![3 => Just(Vec::new()), 1 => subsequence(vec!["page", "ticket"], 1..=2)];
    let verdicts = uniform4(select(vec![Some(true), Some(false), None]));
    let (definitions, delays) = (|| select(vec!["shop", "mail"]), || select(vec![-1, 0, 1, 3 * 24 * 60 * 60]));
    let evaluate = (definitions(), leaving, verdicts, 0..=2_usize, delays());
    let evaluate = evaluate.prop_map(|(definition, left, firing, destinations, after)| Step::Evaluate { definition, left, firing, destinations, after });
    let end = (definitions(), select(vec!["blog", "cart"]), delays()).prop_map(|(definition, name, after)| Step::End { definition, name, after });
    let deliver = (definitions(), 0..2_usize).prop_map(|(definition, destination)| Step::Deliver { definition, destination });
    vec(prop_oneof![3 => evaluate, 1 => end, 2 => deliver], 1..14)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn a_destination_is_owed_each_change_of_what_it_was_told_until_it_answers(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let ((_folder, store), inbox) = (open_store()?, Inbox::default());
        let (receivers, _serving) = inbox.served().await?;
        let (mut now, mut epochs) = (at(0), BTreeMap::new());
        let mut active = BTreeSet::new();
        let mut owed = Vec::new();
        for step in steps {
            match step {
                Step::Evaluate { definition, left, firing, destinations, after } => {
                    now += SignedDuration::from_secs(after);
                    let own = iter::zip(ALERTS, firing).filter(|((owner, ..), _)| *owner == definition).collect::<Vec<_>>();
                    let rules = own.iter().filter(|((_, rule, _), _)| !left.contains(rule)).map(|((_, rule, _), _)| (*rule).to_owned()).collect::<BTreeSet<_>>();
                    let observations = own
                        .iter()
                        .filter(|((_, rule, _), _)| rules.contains(*rule))
                        .map(|((_, rule, service), verdict)| Observation::from_alert(alert(rule, service, *verdict), Severity::Warning))
                        .collect::<Result<_, _>>()?;
                    let selected = receivers.get(..destinations).ok_or("destination count")?;
                    store.observe(definition, Evaluation { rules, observations, ..Evaluation::default() }, now, selected).await?;
                    if epochs.get(definition).is_some_and(|last| *last >= now) {
                        continue;
                    }
                    epochs.insert(definition, now);
                    for ((_, rule, service), verdict) in own {
                        let alert = identity(definition, rule, service);
                        for (index, receiver) in receivers.iter().enumerate() {
                            let key = (receiver.name, alert.clone());
                            let changed = match verdict {
                                _ if left.contains(&rule) || verdict == Some(false) => active.remove(&key).then_some(false),
                                Some(true) if index < destinations => active.insert(key.clone()).then_some(true),
                                _ => None,
                            };
                            owed.extend(changed.map(|notified| (key, notified)));
                        }
                    }
                }
                Step::End { definition, name, after } => {
                    now += SignedDuration::from_secs(after);
                    let service = BTreeMap::from([("name".to_owned(), name.to_owned())]);
                    store.end_observation_subject(definition, &service, now).await?;
                    if epochs.get(definition).is_none_or(|last| *last <= now) {
                        let left = active.extract_if(.., |(_, alert)| alert.definition == definition && alert.subject == subject(name));
                        owed.extend(left.map(|key| (key, false)));
                    }
                }
                Step::Deliver { definition, destination } => {
                    let receiver = receivers.get(destination).ok_or("destination index")?;
                    let delivered = store.deliver_to(definition, core::slice::from_ref(receiver), at(10_000_000)).await?;
                    let arrived = mem::take(&mut inbox.state().notifications).into_iter().map(|held| (held.alert, held.firing)).sorted_by(|left, right| left.0.cmp(&right.0)).collect::<Vec<_>>();
                    let expected = owed
                        .extract_if(.., |((name, alert), _)| *name == receiver.name && alert.definition == definition)
                        .map(|((_, alert), firing)| (alert, firing))
                        .sorted_by(|left, right| left.0.cmp(&right.0))
                        .collect::<Vec<_>>();
                    assert_eq!(usize::try_from(delivered.accepted)?, expected.len());
                    assert_eq!(arrived, expected);
                }
            }
            let occurrences = store.occurrences(false, None, NonZero::<u32>::MAX).await?;
            let rows = store.deliveries(&occurrences).await?;
            assert_eq!(rows.iter().filter(|row| row.retry_at.is_some()).count(), owed.len());
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn only_the_latest_complete_queue_scan_can_recover_missing_jobs() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let send = async |page, second| store.observe_page(SHOP, "dead", page, at(second), &[]).await;
    let jobs = |ids: core::ops::Range<u32>| {
        let firing = ids.map(|id| alert("dead", &id.to_string(), Some(true)));
        evaluation("dead", firing).map(|scan| EvaluationPage::Observed(scan.observations))
    };
    send(jobs(0..100)?, 1).await?;
    send(jobs(100..102)?, 1).await?;
    send(jobs(101..102)?, 2).await?;
    send(EvaluationPage::Complete, 1).await?;
    let active = async || store.occurrences(true, None, NonZero::<u32>::MAX).await;
    assert_eq!(active().await?.len(), 102);
    send(EvaluationPage::Complete, 2).await?;
    send(jobs(0..2)?, 2).await?;
    send(jobs(2..3)?, 1).await?;
    let held = active().await?;
    assert_matches!(held.as_slice(), [incident] if incident.alert == identity(SHOP, "dead", "101") && incident.opened == at(1) && incident.through == at(2));
    Ok(())
}

#[tokio::test]
async fn missing_samples_cannot_end_an_active_limit_after_a_complete_scrape() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let rule = "depth=above:5:0s:3s".parse::<ThresholdRule>()?;
    let series = |second, value| StoredSeries {
        name: "jobs".to_owned(),
        unit: "{job}".to_owned(),
        instrument: Instrument::Gauge,
        resource: BTreeMap::new(),
        attributes: BTreeMap::new(),
        samples: vec![Sample { at: at(second), age: SignedDuration::ZERO, value: Some(value), rate: None }],
    };
    let mut states = Vec::new();
    for (second, samples) in [(1, vec![series(1, 12.0)]), (10, vec![]), (11, vec![series(11, 1.0)])] {
        let alerts = store.thresholds(SHOP, &rule, &samples, |sample| sample.value, at(second)).await?;
        let observed = evaluation(&rule.name, alerts)?;
        store.observe(SHOP, Evaluation { complete: observed.rules.clone(), ..observed }, at(second), &[]).await?;
        states.extend(store.occurrences(false, None, NonZero::<u32>::MAX).await?.into_iter().map(|held| (held.opened, held.firing, held.recovered)));
    }
    assert_eq!(states, [(at(1), Some(true), None), (at(1), None, None), (at(1), Some(false), Some(at(11)))]);
    Ok(())
}

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_any_release_reports_it() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let ([oncall, _], _serving) = Inbox::default().served().await?;
    let destinations = &[oncall];
    let rule = ThresholdRule { name: "silent".to_owned(), bound: Bound::Absent, held: Duration::from_hours(6) };
    let hour = |hour: i64| at(3_600 * hour);
    let series = |sampled: i64| StoredSeries {
        name: "jobs".to_owned(),
        unit: "{job}".to_owned(),
        instrument: Instrument::Gauge,
        resource: BTreeMap::from([("service.name".to_owned(), "mail".into()), ("deployment.id".to_owned(), sampled.into())]),
        attributes: BTreeMap::new(),
        samples: vec![Sample { at: hour(sampled), age: SignedDuration::ZERO, value: Some(3.0), rate: None }],
    };
    let judged = async |definition: &str, window: &[StoredSeries], now: i64| store.thresholds(definition, &rule, window, |sample| sample.value, hour(now)).await;
    assert_matches!(judged(SHOP, &[series(1)], 0).await?.as_slice(), [], "a series is not absent before it is first seen");
    let mut firing = Vec::new();
    for now in 0..=56 {
        let window = [0, 56].into_iter().filter(|sampled| (now - 5..=now).contains(sampled)).map(series).collect::<Vec<_>>();
        let alerts = judged(SHOP, &window, now).await?;
        assert_matches!(judged("mail", &[], now).await?.as_slice(), [], "another definition knows nothing of the subjects of this one");
        assert_matches!(alerts.as_slice(), [alert] if alert.subject.get("metric").is_some_and(|name| name == "jobs"), "hour {now}");
        firing.extend(alerts.iter().filter(|alert| alert.firing == Some(true)).map(|_| now));
        store.observe(SHOP, evaluation("silent", alerts)?, hour(now), destinations).await?;
    }
    assert_eq!(firing, (6..=55).collect::<Vec<_>>());
    assert_eq!(pending(&store, SHOP).await?, [true, false]);

    store.observe(SHOP, evaluation("silent", judged(SHOP, &[], 62).await?)?, hour(62), destinations).await?;
    let mail = BTreeMap::from([("service.name".to_owned(), "mail".to_owned())]);
    store.end_observation_subject(SHOP, &mail, hour(63)).await?;
    assert_matches!(judged(SHOP, &[], 64).await?.as_slice(), [], "a subject that was ended is forgotten");
    assert_eq!(pending(&store, SHOP).await?, [true, false, true, false]);
    Ok(())
}

#[tokio::test]
async fn an_incident_continues_in_a_file_whose_alert_table_an_earlier_release_declared() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let path = folder.path().join("checks.sqlite");
    let ([oncall, _], _serving) = Inbox::default().served().await?;
    let destinations = &[oncall];
    assert_matches!(pending(&store, SHOP).await?.as_slice(), []);
    assert!(!fs_err::exists(&path)?, "reading a store that is absent creates none");
    let began = at(-24) + SignedDuration::from_nanos(5);
    let condition = |firing| evaluation("availability", [alert("availability", "cart", Some(firing))]);
    store.observe(SHOP, condition(true)?, began, destinations).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("ALTER TABLE monitoring_occurrence ADD COLUMN note TEXT").execute(&mut file).await?;
    let reopened = MonitoringStore::new(&path);
    let active = reopened.occurrences(true, None, NonZero::<u32>::MIN).await?;
    assert_matches!(&*active, [held] if held.alert == identity("shop", "availability", "cart") && held.opened == began);
    assert_eq!(pending(&reopened, SHOP).await?, [true]);
    reopened.observe(SHOP, condition(false)?, at(25), destinations).await?;
    assert_eq!(pending(&reopened, SHOP).await?, [true, false]);
    Ok(())
}

#[tokio::test]
async fn a_refusal_is_named_with_its_reason_though_the_store_fails_after_it() -> Result<(), Failure> {
    let ((folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let destinations = &[oncall];
    receiver.state().answer = StatusCode::BAD_REQUEST;
    receiver.state().reason = "evidence is too deep. ".repeat(1_000_000);
    let condition = |firing| evaluation("availability", [alert("availability", "cart", Some(firing))]);
    store.observe(SHOP, condition(true)?, at(24), destinations).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("checks.sqlite"))).await?;
    sqlx::raw_sql("CREATE TRIGGER failing BEFORE UPDATE OF refused ON monitoring_delivery BEGIN SELECT RAISE(ABORT, 'disk full'); END").execute(&mut file).await?;
    let deliveries = store.deliver_to(SHOP, destinations, at(25)).await?;
    assert_matches!(&*deliveries.failures, [failure] if matches!(&failure.source, DeliveryError::Record { outcome, .. } if outcome.contains("evidence is too deep.") && outcome.len() < 65_536));
    assert_eq!(pending(&store, SHOP).await?, [true]);
    sqlx::raw_sql("DROP TRIGGER failing").execute(&mut file).await?;
    receiver.state().reason.clear();
    let refused = store.deliver_to(SHOP, destinations, at(50)).await?;
    assert_matches!(&*refused.failures, [failure] if failure.retry_at.is_none());
    let cart = identity("shop", "availability", "cart");
    assert!(store.accepted(core::slice::from_ref(&cart)).await?.is_empty());
    store.observe(SHOP, condition(false)?, at(51), destinations).await?;
    store.observe(SHOP, condition(true)?, at(52), destinations).await?;
    receiver.state().answer = StatusCode::OK;
    assert_eq!(store.deliver_to(SHOP, destinations, at(53)).await?.accepted, 2);
    assert_eq!(store.accepted(core::slice::from_ref(&cart)).await?, [cart].into());
    Ok(())
}

#[tokio::test]
async fn a_repeated_notification_carries_the_key_of_the_first() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let destinations = &[oncall];
    for (firing, second) in [(true, 24), (false, 25)] {
        let condition = evaluation("availability", [alert("availability", "cart", Some(firing))])?;
        store.observe(SHOP, condition, at(second), destinations).await?;
    }
    let owed = store.delivery_status(SHOP, None).await?.into_iter().map(|held| held.delivery).collect::<Vec<_>>();
    receiver.state().answer = StatusCode::SERVICE_UNAVAILABLE;
    store.deliver_to(SHOP, destinations, at(26)).await?;
    let ([replacement, _], _replacement) = Inbox::default().served().await?;
    assert_eq!(store.deliver_to(SHOP, &[replacement], at(40)).await?.accepted, 0);
    receiver.state().answer = StatusCode::OK;
    let (one, other) = tokio::join!(store.deliver_to(SHOP, destinations, at(40)), store.deliver_to(SHOP, destinations, at(40)));
    assert!(one?.failures.is_empty() && other?.failures.is_empty());
    let ReceiverState { keys, notifications, .. } = mem::take(&mut *receiver.state());
    assert_eq!(keys, notifications.iter().map(|held| held.delivery.clone()).collect::<Vec<_>>(), "the header names the notification");
    assert_eq!((keys.first(), keys.iter().unique().collect::<Vec<_>>()), (owed.first(), owed.iter().collect()), "the one whose answer was lost comes first and again");
    assert!(notifications.last().is_some_and(|held| !held.firing) && pending(&store, SHOP).await?.is_empty(), "the end is told last");
    Ok(())
}

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    store.retain(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| store.record_check(&Check { probe, endpoint: String::new(), started: at(second), .. }).await;
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    let availability = Alert { rule: "availability".to_owned(), subject: cart.into(), firing: Some(true), evidence: () };
    store.observe(SHOP, evaluation("availability", [availability])?, at(15), &[]).await?;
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
    let (_folder, store) = open_store()?;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = at(600);
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some("503")), (cart, 540, None), (mail, 420, None), (cart, 600, Some("late"))] {
        let failure = failure.map(|kind: &str| probes::Failure { kind: kind.to_owned(), message: String::new() });
        store.record_check(&Check { probe, endpoint: String::new(), started: at(second), failure, .. }).await?;
    }
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.met), (Availability { available: 1, failed: 1, unobserved: 1 }, None));

    store.retain(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, at(601), end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
