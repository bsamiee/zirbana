use core::{assert_matches, iter, mem, num::NonZero, time::Duration};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};

use axum::body::{Body, Bytes};
use axum::{Router, http::HeaderMap};
use futures::stream;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::sample::{select, subsequence};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform4, collection::vec};
use proptest::{prop_oneof, property_test, test_runner::Config};
use reqwest::StatusCode;
use rstest::rstest;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::task::{JoinSet, spawn_blocking};
use zirbana_faults::{Fault, Line, ran, unflushed, wire::served};
use zirbana_monitoring::alerts::{Alert, AlertIdentity, Bound, Severity, ThresholdRule};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{self, Check, ProbeIdentity};
use zirbana_monitoring::storage::lifecycle::{Evaluation, EvaluationPage, Observation};
use zirbana_monitoring::storage::{DeliveryError, DeliveryFailure, DeliveryReport, Destination, Notification, Receiver, SlackRetry, StoreError};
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

#[derive(Debug, Clone, Copy)]
enum Lost {
    Reply,
    Sender,
    Receipt,
}

async fn slack_alert(store: &MonitoringStore, endpoint: &str) -> Result<[Destination<'static>; 1], Failure> {
    let receiver = Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?;
    let destinations = [Destination { name: "oncall", receiver, .. }];
    let notice = Alert { rule: "availability".to_owned(), subject: subject("cart"), firing: Some(true), evidence: "x".repeat(5_000) };
    store.observe(SHOP, evaluation("availability", [notice])?, at(1), &destinations).await?;
    Ok(destinations)
}

async fn during_slack_warning<T>(
    store: MonitoringStore,
    destination: Destination<'static>,
    respond: impl AsyncFnOnce(SlackRetry) -> Result<T, StoreError>,
) -> Result<(Result<DeliveryReport, StoreError>, T), Failure> {
    let (warning, mut warned) = tokio::sync::mpsc::channel(1);
    let delivery = spawn_blocking(move || {
        let warn = |retry| {
            let (resume, wait) = std::sync::mpsc::channel::<()>();
            drop(warning.try_send((retry, resume)));
            _ = wait.recv();
        };
        Handle::current().block_on(store.deliver_to(SHOP, &[Destination { on_slack_retry: Some(&warn), ..destination }], at(100)))
    });
    let response = async move {
        let (retry, resume) = warned.recv().await.ok_or("no retry warning")?;
        let result = respond(retry).await;
        resume.send(())?;
        result.map_err(Failure::from)
    };
    let (report, outcome) = tokio::join!(delivery, response);
    Ok((report?, outcome?))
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

// --- [OBSERVATIONS]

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

// --- [RECEIPTS]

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
    assert_matches!(&*deliveries.failures, [failure] if matches!(&failure.source, DeliveryError::Record { outcome: Err(error), .. }
        if matches!(&**error, DeliveryError::Http { status: StatusCode::BAD_REQUEST, reason: Some(reason), .. } if reason.len() <= 4_096)), "the original refusal and bounded response survive a recording failure");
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

// --- [SLACK]

#[rstest]
#[case::no_room("x".repeat(4_000))]
#[case::later_escape(format!("{}&", "x".repeat(4_000 - "\nOccurrence &amp;".len() - 4)))]
#[tokio::test]
async fn slack_refuses_an_occurrence_that_cannot_fit_with_every_character_before_posting(#[case] occurrence: String) -> Result<(), Failure> {
    let requests = Arc::new(Line::intact());
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::SERVICE_UNAVAILABLE).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let notification = Notification {
        delivery: "delivery".to_owned(),
        occurrence,
        severity: Severity::Warning,
        alert: identity(SHOP, "availability", "cart"),
        firing: true,
        since: at(1),
        through: at(2),
        evidence: "cart & checkout".into(),
    };
    let result = Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?.send(&notification).await;
    assert_matches!((result, requests.met()), (Err(DeliveryError::Setting(_)), 0));
    Ok(())
}

#[tokio::test]
async fn takeover_during_a_slack_warning_prevents_a_stale_resend() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unanswered, 1));
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::SERVICE_UNAVAILABLE).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let replacement = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let targets = [Destination { name: destination.name, receiver: Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?, .. }];
    let first = store.deliver_to(SHOP, &targets, at(2)).await?;
    assert_matches!(first.failures.as_slice(), [failure] if failure.uncertain_part == Some(2));
    let (delayed, completed) = during_slack_warning(store, destination, async |_| replacement.deliver_to(SHOP, &targets, at(200)).await).await?;
    assert_matches!(delayed, Err(StoreError::Displaced { .. }));
    assert_eq!((completed.accepted, requests.met()), (1, 3), "only the new owner can resend part two");
    Ok(())
}

#[tokio::test]
async fn a_silence_between_slack_parts_delays_only_the_unposted_tail() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Held, 0));
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let destinations = slack_alert(&store, &endpoint).await?;
    let mut sending = core::pin::pin!(store.deliver_to(SHOP, &destinations, at(2)));
    assert_matches!(requests.until_killed(sending.as_mut()).await, None);
    let operator = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let silence = operator.silence(SHOP, None, &subject("cart"), at(100), at(2), None).await?;
    requests.release();
    let paused = sending.await?;
    assert_eq!((requests.met(), paused.accepted, paused.failures.len()), (1, 0, 0));
    assert_matches!(store.delivery_status(SHOP, None).await?.as_slice(), [pending]
        if pending.completed_parts == 1 && pending.uncertain_part.is_none() && !pending.uncertain && pending.retry_at.is_some());
    let resumed = store.deliver_to(SHOP, &destinations, silence.until).await?;
    assert_eq!((requests.met(), resumed.accepted), (2, 1));
    Ok(())
}

#[tokio::test]
async fn acknowledging_a_slack_retry_warning_suppresses_the_resend_but_preserves_recovery() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unanswered, 1));
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::SERVICE_UNAVAILABLE).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let first = store.deliver_to(SHOP, core::slice::from_ref(&destination), at(2)).await?;
    assert_matches!(first.failures.as_slice(), [failure] if failure.uncertain_part == Some(2));
    let operator = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let (paused, acknowledged) = during_slack_warning(store.clone(), destination, async |retry: SlackRetry| operator.acknowledge_alert(&retry.occurrence, at(100)).await).await?;
    assert_eq!(acknowledged.and_then(|occurrence| occurrence.acknowledged), Some(at(100)));
    let paused = paused?;
    assert_eq!((requests.met(), paused.accepted, paused.failures.len()), (2, 0, 0));
    assert_matches!(store.delivery_status(SHOP, None).await?.as_slice(), [firing]
        if firing.suppressed.is_some() && firing.completed_parts == 1 && firing.uncertain_part == Some(2) && firing.uncertain);
    let destinations = [Destination { name: "oncall", receiver: Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?, .. }];
    store.observe(SHOP, evaluation("availability", [alert("availability", "cart", Some(false))])?, at(101), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(102)).await?;
    assert_eq!((requests.met(), recovery.accepted), (3, 1));
    Ok(())
}

#[tokio::test]
async fn a_late_slack_receipt_cannot_advance_another_senders_delivery() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Held, 0));
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let warnings = Mutex::new(Vec::new());
    let warn = |retry: SlackRetry| warnings.lock().push((requests.met(), retry.part));
    let destinations = [Destination { on_slack_retry: Some(&warn), ..destination }];
    let mut late = core::pin::pin!(store.deliver_to(SHOP, &destinations, at(2)));
    assert_matches!(requests.until_killed(late.as_mut()).await, None);
    let replacement = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let takeover = replacement.deliver_to(SHOP, &destinations, at(100)).await?;
    requests.release();
    let displaced = late.await?;
    assert_matches!(displaced.failures.as_slice(), [failure] if failure.retry_at.is_none()
        && matches!(&failure.source, DeliveryError::Record { outcome: Ok(_), source: StoreError::Displaced { .. } }));
    assert_eq!((takeover.accepted, requests.met(), warnings.lock().as_slice()), (1, 3, [(1, 1)].as_slice()));
    assert_matches!(store.delivery_status(SHOP, None).await?.as_slice(), [done] if done.completed_parts == 2 && done.accepted.is_some() && !done.uncertain);
    Ok(())
}

#[tokio::test]
async fn a_refused_slack_tail_leaves_a_known_partial_firing_that_still_needs_recovery() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unsent, 1));
    let held = Arc::clone(&requests);
    let receiver = async move || held.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let destinations = slack_alert(&store, &endpoint).await?;
    let attempted = store.deliver_to(SHOP, &destinations, at(2)).await?;
    assert_matches!(&*attempted.failures, [failure] if matches!(failure.source, DeliveryError::Http { status: StatusCode::BAD_REQUEST, .. }) && failure.retry_at.is_none() && failure.uncertain_part.is_none(), "the second part was refused");
    store.observe(SHOP, evaluation("availability", [alert("availability", "cart", Some(false))])?, at(3), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(4)).await?;
    let status = store.delivery_status(SHOP, None).await?;
    assert_matches!(&*status, [firing, end] if firing.completed_parts == 1 && firing.refused.is_some() && !firing.uncertain && end.accepted.is_some() && !end.firing, "a partial firing still needs recovery");
    assert_eq!((recovery.accepted, requests.met()), (1, 3), "only recovery follows a permanent refusal");
    Ok(())
}

#[rstest]
#[case::silenced(Some(Duration::from_mins(1)))]
#[case::refused(None)]
#[tokio::test]
async fn recovery_follows_an_unconfirmed_first_part_even_after_retries_end(#[case] silence: Option<Duration>) -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unanswered, 0));
    let held = Arc::clone(&requests);
    let (endpoint, _serving) = served(Router::new().fallback(async move || {
        let answer = match (silence, held.met()) {
            (None, 1) => Err(StatusCode::BAD_REQUEST),
            _ => Ok("ok"),
        };
        held.call(core::future::ready(answer), || StatusCode::SERVICE_UNAVAILABLE).await
    }))
    .await?;
    let destinations = slack_alert(&store, &endpoint).await?;
    let first = store.deliver_to(SHOP, &destinations, at(2)).await?;
    assert_matches!(&*first.failures, [failure] if failure.uncertain_part == Some(1));
    let expected = match silence {
        Some(duration) => {
            store.silence(SHOP, None, &subject("cart"), at(4).checked_add(duration)?, at(4), None).await?;
            2
        }
        None => {
            let retry = store.deliver_to(SHOP, &destinations, at(5)).await?;
            assert_matches!(&*retry.failures, [failure] if failure.uncertain_part == Some(1) && failure.retry_at.is_none()
                && matches!(failure.source, DeliveryError::Http { status: StatusCode::BAD_REQUEST, .. }));
            3
        }
    };
    store.observe(SHOP, evaluation("availability", [alert("availability", "cart", Some(false))])?, at(6), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(100)).await?;
    assert_eq!((recovery.accepted, requests.met()), (1, expected));
    assert_matches!(&*store.delivery_status(SHOP, None).await?, [firing, end]
        if firing.completed_parts == 0 && firing.uncertain_part == Some(1) && firing.uncertain
            && firing.suppressed.is_some() == silence.is_some() && firing.refused.is_some() == silence.is_none()
            && !end.firing && end.accepted.is_some());
    Ok(())
}

#[rstest]
#[case::lost_reply(Lost::Reply)]
#[case::interrupted(Lost::Sender)]
#[case::lost_receipt(Lost::Receipt)]
#[tokio::test]
async fn an_unconfirmed_slack_part_survives_restart_and_rate_limiting(#[case] lost: Lost) -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let line = Arc::new(match lost {
        Lost::Reply => Line::new(Fault::Unanswered, 1),
        Lost::Sender => Line::new(Fault::Held, 1),
        Lost::Receipt => Line::intact(),
    });
    let (inbox, replies) = (Arc::clone(&requests), Arc::clone(&line));
    let (endpoint, _serving) = served(Router::new().fallback(async move |body: Bytes| {
        inbox.lock().push(body);
        let response = replies.call(core::future::ready(Ok("ok")), || io::Error::from(io::ErrorKind::ConnectionReset)).await;
        let status = match replies.met() {
            3 => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::OK,
        };
        (status, Body::from_stream(stream::once(core::future::ready(response))))
    }))
    .await?;
    let warnings = Mutex::new(Vec::new());
    let warn = |retry: SlackRetry| warnings.lock().push((requests.lock().len(), retry));
    let [destination] = slack_alert(&store, &endpoint).await?;
    let destinations = [Destination { on_slack_retry: Some(&warn), ..destination }];
    let path = folder.path().join("checks.sqlite");
    if matches!(lost, Lost::Receipt) {
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
        sqlx::raw_sql("CREATE TRIGGER lost BEFORE UPDATE OF accepted ON monitoring_delivery WHEN NEW.attempts = 1 BEGIN SELECT RAISE(ABORT, 'disk full'); END").execute(&mut db).await?;
    }
    let first = line.until_killed(store.deliver_to(SHOP, &destinations, at(2))).await.transpose()?;
    line.release();
    let failures = first.as_ref().map(|report| report.failures.as_slice());
    match lost {
        Lost::Sender => assert_matches!(failures, None, "the sender stopped while waiting for the reply"),
        Lost::Receipt => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Record { outcome: Ok(_), .. }, uncertain_part: Some(2), .. }])),
        Lost::Reply => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Request(_) | DeliveryError::Reply(_), uncertain_part: Some(2), .. }])),
    }
    drop(store);
    let reopened = MonitoringStore::new(&path);
    let status = reopened.delivery_status(SHOP, None).await?;
    let [pending] = status.as_array::<1>().ok_or("expected a single pending Slack delivery")?;
    assert_eq!((pending.completed_parts, pending.uncertain_part, pending.uncertain), (1, Some(2), true), "the last request's reply is missing");
    let throttled = reopened.deliver_to(SHOP, &destinations, at(100)).await?;
    assert_matches!(throttled.failures.as_slice(), [DeliveryFailure { source: DeliveryError::Http { status: StatusCode::TOO_MANY_REQUESTS, .. }, uncertain_part: Some(2), .. }]);
    let concurrent = MonitoringStore::new(&path);
    let (left, right) = tokio::join!(reopened.deliver_to(SHOP, &destinations, at(200)), concurrent.deliver_to(SHOP, &destinations, at(200)));
    assert_eq!(left?.accepted + right?.accepted, 1, "only one sender owns the retry");
    let attempts = reopened.attempts(&pending.delivery).await?;
    let history = attempts.iter().map(|part| (part.completed_parts, part.uncertain_part, part.resent_part)).collect::<Vec<_>>();
    assert_eq!(history, [(1, Some(2), None), (1, None, Some(2)), (2, None, Some(2))], "each retry identifies the part that might be duplicated");
    let settled = reopened.delivery_status(SHOP, None).await?;
    assert_matches!(settled.as_slice(), [done] if done.accepted.is_some() && done.completed_parts == 2 && done.uncertain_part.is_none() && !done.uncertain, "both parts confirmed");
    let duplicate = SlackRetry { delivery: pending.delivery.clone(), occurrence: pending.occurrence.clone(), receiver: pending.receiver.clone(), part: 2 };
    assert_eq!(warnings.lock().as_slice(), [(2, duplicate.clone()), (3, duplicate)], "the duplicate warning comes before each resend");
    assert_matches!(requests.lock().as_slice(), [head, tail, limited, accepted] if head != tail && tail == limited && tail == accepted, "only the unconfirmed part repeats");
    Ok(())
}

// --- [WEBHOOKS]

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

// --- [PROBES]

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
