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
use serde_json::{Deserializer, json};
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::task::{JoinSet, spawn_blocking};
use zirbana_faults::{Fault, Line, ran, unflushed, wire::served};
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{self, Check, FailureKind, ProbeIdentity};
use zirbana_monitoring::storage::{
    DeliveryError, DeliveryFailure, DeliveryReport, DeliveryState, DeliveryStatus, Destination, MetricRule, Notification, Occurrence, Reading, Receiver, Resend, StoreError,
};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::{Batch, Protocol, ServiceIdentity, Signal, TelemetryStore};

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

fn alert(rule: &str, name: &str, state: AlertState) -> Alert<()> { Alert { rule: rule.to_owned(), subject: subject(name), state, severity: Severity::Warning, evidence: () } }

fn identity(definition: &str, rule: &str, name: &str) -> AlertIdentity { AlertIdentity { definition: definition.to_owned(), rule: rule.to_owned(), subject: subject(name) } }

fn evaluation<Evidence>(rule: &str, alerts: impl IntoIterator<Item = Alert<Evidence>>) -> Evaluation<Evidence> {
    Evaluation { rules: [rule.to_owned()].into(), alerts: alerts.into_iter().collect(), coverage: Coverage::default() }
}

fn availability(state: AlertState) -> Evaluation<()> { evaluation("availability", [alert("availability", "cart", state)]) }

async fn gauge(telemetry: &TelemetryStore, deployment: i64, samples: &[(i64, f64)]) -> Result<(), Failure> {
    let points = samples.iter().map(|(second, value)| json!({ "timeUnixNano": (second * 1_000_000_000).to_string(), "asDouble": value })).collect::<Vec<_>>();
    let resource = json!({ "attributes": [{ "key": "service.name", "value": { "stringValue": "mail" } }, { "key": "deployment.id", "value": { "intValue": deployment.to_string() } }] });
    let request = json!({ "resourceMetrics": [{ "resource": resource, "scopeMetrics": [{ "metrics": [{ "name": "jobs", "unit": "{job}", "gauge": { "dataPoints": points } }] }] }] });
    let batch = Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?)?;
    let received = samples.iter().map(|(second, _)| at(*second)).max().unwrap_or(Timestamp::UNIX_EPOCH);
    telemetry.record(&batch, received, None, &[]).await?;
    Ok(())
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
    let evidence = "x".repeat(5_000);
    let alert = Alert { rule: "availability".to_owned(), subject: subject("cart"), state: AlertState::Firing, severity: Severity::Warning, evidence };
    store.observe(SHOP, &evaluation("availability", [alert]), at(1), &destinations).await?;
    Ok(destinations)
}

async fn during_resend_warning<T>(
    store: MonitoringStore,
    destination: Destination<'static>,
    respond: impl AsyncFnOnce(Resend) -> Result<T, StoreError>,
) -> Result<(Result<DeliveryReport, StoreError>, T), Failure> {
    let (warning, mut warned) = tokio::sync::mpsc::channel(1);
    let delivery = spawn_blocking(move || {
        let warn = |resend| {
            let (resume, wait) = std::sync::mpsc::channel::<()>();
            drop(warning.try_send((resend, resume)));
            _ = wait.recv();
        };
        Handle::current().block_on(store.deliver_to(SHOP, &[Destination { on_resend: &warn, ..destination }], at(100)))
    });
    let response = async move {
        let (resend, resume) = warned.recv().await.ok_or("no resend warning")?;
        let result = respond(resend).await;
        resume.send(())?;
        result.map_err(Failure::from)
    };
    let (report, outcome) = tokio::join!(delivery, response);
    Ok((report?, outcome?))
}

const fn is_pending(delivery: &DeliveryStatus) -> bool { matches!(delivery.state, DeliveryState::Pending { .. }) }

async fn occurrences(store: &MonitoringStore, active: bool) -> Result<Vec<Occurrence>, StoreError> { Ok(store.history(active, None, NonZero::<u32>::MAX, Timestamp::MIN).await?.alerts) }

async fn deliveries(store: &MonitoringStore) -> Result<Vec<DeliveryStatus>, StoreError> { Ok(store.history(false, None, NonZero::<u32>::MAX, Timestamp::MIN).await?.deliveries) }

async fn pending(store: &MonitoringStore) -> Result<Vec<bool>, StoreError> { Ok(deliveries(store).await?.into_iter().filter(is_pending).map(|delivery| delivery.firing).collect()) }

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
            let mut state = inbox.state();
            state.keys.extend(headers.get("idempotency-key").and_then(|key| key.to_str().ok()).map(str::to_owned));
            state.notifications.extend(Notification::deserialize(&mut Deserializer::from_slice(&body)));
            (state.answer, state.reason.clone())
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
    Evaluate { definition: &'static str, left: Vec<&'static str>, states: [AlertState; 4], destinations: usize, after: i64 },
    End { definition: &'static str, name: &'static str, after: i64 },
    Deliver { definition: &'static str, destination: usize },
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let leaving = prop_oneof![3 => Just(Vec::new()), 1 => subsequence(vec!["page", "ticket"], 1..=2)];
    let (definitions, delays) = (|| select(vec!["shop", "mail"]), || select(vec![-1, 0, 1, 3 * 24 * 60 * 60]));
    let evaluate = (definitions(), leaving, uniform4(select(vec![AlertState::Firing, AlertState::Clear, AlertState::Undetermined])), 0..=2_usize, delays());
    let evaluate = evaluate.prop_map(|(definition, left, states, destinations, after)| Step::Evaluate { definition, left, states, destinations, after });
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
                Step::Evaluate { definition, left, states, destinations, after } => {
                    now += SignedDuration::from_secs(after);
                    let own = iter::zip(ALERTS, states).filter(|((owner, ..), _)| *owner == definition).collect::<Vec<_>>();
                    let rules = own.iter().filter(|((_, rule, _), _)| !left.contains(rule)).map(|((_, rule, _), _)| (*rule).to_owned()).collect::<BTreeSet<_>>();
                    let alerts = own.iter().filter(|((_, rule, _), _)| rules.contains(*rule)).map(|((_, rule, service), state)| alert(rule, service, *state)).collect();
                    let selected = receivers.get(..destinations).ok_or("destination count")?;
                    store.observe(definition, &Evaluation { rules, alerts, coverage: Coverage::default() }, now, selected).await?;
                    if epochs.get(definition).is_some_and(|last| *last >= now) {
                        continue;
                    }
                    epochs.insert(definition, now);
                    for ((_, rule, service), state) in own {
                        let alert = identity(definition, rule, service);
                        for (index, receiver) in receivers.iter().enumerate() {
                            let key = (receiver.name, alert.clone());
                            let changed = match state {
                                _ if left.contains(&rule) => active.remove(&key).then_some(false),
                                AlertState::Clear => active.remove(&key).then_some(false),
                                AlertState::Firing if index < destinations => active.insert(key.clone()).then_some(true),
                                AlertState::Firing | AlertState::Undetermined => None,
                            };
                            owed.extend(changed.map(|notified| (key, notified)));
                        }
                    }
                }
                Step::End { definition, name, after } => {
                    now += SignedDuration::from_secs(after);
                    let service = BTreeMap::from([("name".to_owned(), name.to_owned())]);
                    store.end_subject(definition, &service, now).await?;
                    if epochs.get(definition).is_none_or(|last| *last <= now) {
                        let left = active.extract_if(.., |(_, alert)| alert.definition == definition && alert.subject == subject(name));
                        owed.extend(left.map(|key| (key, false)));
                    }
                }
                Step::Deliver { definition, destination } => {
                    let receiver = receivers.get(destination).ok_or("destination index")?;
                    let delivered = store.deliver_to(definition, core::slice::from_ref(receiver), at(10_000_000)).await?;
                    let arrived = mem::take(&mut inbox.state().notifications)
                        .into_iter()
                        .map(|notification| (notification.alert, notification.firing))
                        .sorted_by(|left, right| left.0.cmp(&right.0))
                        .collect::<Vec<_>>();
                    let expected = owed
                        .extract_if(.., |((name, alert), _)| *name == receiver.name && alert.definition == definition)
                        .map(|((_, alert), firing)| (alert, firing))
                        .sorted_by(|left, right| left.0.cmp(&right.0))
                        .collect::<Vec<_>>();
                    assert_eq!(usize::try_from(delivered.accepted)?, expected.len());
                    assert_eq!(arrived, expected);
                }
            }
            assert_eq!(deliveries(&store).await?.iter().filter(|delivery| is_pending(delivery)).count(), owed.len());
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn only_the_latest_complete_queue_scan_can_recover_missing_jobs() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let scan = async |jobs: core::ops::Range<u32>, coverage, second| {
        let alerts = jobs.map(|id| alert("dead", &id.to_string(), AlertState::Firing));
        store.observe(SHOP, &Evaluation { coverage, ..evaluation("dead", alerts) }, at(second), &[]).await
    };
    scan(0..100, Coverage::Continued, 1).await?;
    scan(100..102, Coverage::Continued, 1).await?;
    scan(101..102, Coverage::Continued, 2).await?;
    scan(0..0, Coverage::default(), 1).await?;
    let active = async || occurrences(&store, true).await;
    assert_eq!(active().await?.len(), 102);
    scan(0..0, Coverage::default(), 2).await?;
    scan(0..2, Coverage::Continued, 2).await?;
    scan(2..3, Coverage::Continued, 1).await?;
    let open = active().await?;
    assert_matches!(open.as_slice(), [occurrence] if occurrence.alert == identity(SHOP, "dead", "101") && occurrence.opened == at(1) && occurrence.through == at(2));
    Ok(())
}

#[tokio::test]
async fn an_evaluation_ends_the_alerts_it_no_longer_names_apart_from_unread_subjects() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let address = |address: &str| BTreeMap::from([("address".to_owned(), address.to_owned())]);
    let drift = |name: &str| Alert { subject: address(name).into_iter().chain(subject("agent")).collect(), ..alert("drift", name, AlertState::Firing) };
    let missing = |unread: BTreeMap<String, String>| Evaluation { coverage: Coverage::Except([unread].into()), ..evaluation::<()>("drift", []) };
    store.observe(SHOP, &evaluation("drift", ["machine:edge", "machine:edge/ingress", "machine:edge2", "machine:web"].map(drift)), at(1), &[]).await?;
    store.observe(SHOP, &missing(address("machine:edge")), at(2), &[]).await?;
    let states =
        async || Ok::<_, StoreError>(occurrences(&store, false).await?.into_iter().filter_map(|alert| Some((alert.alert.subject.get("address")?.clone(), alert.state))).collect::<BTreeMap<_, _>>());
    let expected = [("machine:edge", AlertState::Undetermined), ("machine:edge/ingress", AlertState::Undetermined), ("machine:edge2", AlertState::Clear), ("machine:web", AlertState::Clear)];
    let expected = BTreeMap::from(expected.map(|(address, state)| (address.to_owned(), state)));
    assert_eq!(states().await?, expected, "alerts beside an unread machine");
    store.observe(SHOP, &missing(BTreeMap::new()), at(3), &[]).await?;
    assert_eq!(states().await?, expected, "an unread subject without labels stands for every alert");
    Ok(())
}

#[tokio::test]
async fn a_recovered_alert_leaves_with_its_age_once_its_receiver_answered() -> Result<(), Failure> {
    let ((_folder, store), inbox) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = inbox.served().await?;
    let destinations = &[oncall];
    store.retain_alerts(Duration::from_mins(1)).await?;
    for (state, second) in [(AlertState::Firing, 1), (AlertState::Clear, 2), (AlertState::Clear, 100)] {
        store.observe(SHOP, &availability(state), at(second), destinations).await?;
    }
    let owed = occurrences(&store, false).await?.len();
    let delivered = store.deliver_to(SHOP, destinations, at(100)).await?;
    store.observe(SHOP, &availability(AlertState::Clear), at(101), destinations).await?;
    assert_eq!((owed, delivered.accepted, occurrences(&store, false).await?.len()), (1, 2, 0));
    Ok(())
}

// --- [METRICS]

#[tokio::test]
async fn missing_samples_cannot_end_an_active_limit_after_a_complete_scrape() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, &[(1, 12.0), (11, 1.0)]).await?;
    let metric = MetricRule { rule: "depth=above:5:0s:3s".parse()?, metric: "jobs".to_owned(), .. };
    let mut states = Vec::new();
    for second in [1, 10, 11] {
        let alerts = store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(second), at(100)).await?;
        store.observe(SHOP, &evaluation("depth", alerts), at(second), &[]).await?;
        states.extend(occurrences(&store, false).await?.into_iter().map(|occurrence| (occurrence.opened, occurrence.state, occurrence.through)));
    }
    assert_eq!(states, [(at(1), AlertState::Firing, at(1)), (at(1), AlertState::Undetermined, at(10)), (at(1), AlertState::Clear, at(11))]);
    Ok(())
}

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_any_release_reports_it() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    let ([oncall, _], _serving) = Inbox::default().served().await?;
    let destinations = &[oncall];
    let metric = MetricRule { rule: "silent=absent:6h".parse()?, metric: "jobs".to_owned(), .. };
    let hour = |hour: i64| 3_600 * hour;
    let evaluate = async |now: i64| store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(hour(now)), at(hour(now))).await;
    assert_matches!(evaluate(1).await?.as_slice(), [], "a series is not absent before it is first seen");
    for (deployment, sampled) in [(1, 1), (2, 57)] {
        gauge(&telemetry, deployment, &[(hour(sampled), 3.0)]).await?;
    }
    let mut firing = Vec::new();
    for now in 1..=57 {
        let alerts = evaluate(now).await?;
        assert_matches!(alerts.as_slice(), [alert] if alert.subject.get("metric").is_some_and(|name| name == "jobs"), "hour {now}");
        firing.extend(alerts.iter().filter(|alert| alert.state == AlertState::Firing).map(|_| now));
        store.observe(SHOP, &evaluation("silent", alerts), at(hour(now)), destinations).await?;
    }
    assert_eq!((firing, pending(&store).await?), ((7..=56).collect::<Vec<_>>(), vec![true, false]));

    store.observe(SHOP, &evaluation("silent", evaluate(63).await?), at(hour(63)), destinations).await?;
    let mail = BTreeMap::from([("service.name".to_owned(), "mail".to_owned())]);
    store.end_subject(SHOP, &mail, at(hour(64))).await?;
    assert_matches!(evaluate(65).await?.as_slice(), [], "a subject that was ended is forgotten");
    assert_eq!(pending(&store).await?, [true, false, true, false]);
    Ok(())
}

#[rstest]
#[case::spread(&[(1, 5.0), (4, 6.0), (7, 7.0), (10, 8.0)], AlertState::Firing)]
#[case::restarted_counter(&[(1, 5.0), (4, 1.0), (7, 2.0), (10, 3.0)], AlertState::Firing)]
#[case::within_the_limit(&[(1, 5.0), (4, 5.0), (7, 6.0), (10, 7.0)], AlertState::Clear)]
#[case::first_seen_in_the_window(&[(4, 5.0), (7, 6.0), (10, 7.0)], AlertState::Undetermined)]
#[case::gap(&[(1, 5.0), (4, 5.0), (10, 6.0)], AlertState::Undetermined)]
#[case::gap_after_the_limit(&[(1, 5.0), (3, 8.0), (10, 8.0)], AlertState::Firing)]
#[tokio::test]
async fn an_increase_is_decided_once_no_missing_sample_can_change_it(#[case] samples: &[(i64, f64)], #[case] state: AlertState) -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, samples).await?;
    let metric = MetricRule { rule: "restarts=above:2:0s:3s".parse()?, metric: "jobs".to_owned(), reading: Reading::Increase(Duration::from_secs(9)), .. };
    let alerts = store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(10), at(10)).await?;
    assert_eq!(alerts.iter().map(|alert| alert.state).collect::<Vec<_>>(), [state]);
    Ok(())
}

#[rstest]
#[case::other_metric("queues", None, "")]
#[case::other_service("jobs", Some("web"), "")]
#[case::excepted_label("jobs", None, "service.name")]
#[tokio::test]
async fn an_alert_ends_once_its_rule_covers_the_series_no_longer(#[case] changed: &str, #[case] service: Option<&str>, #[case] except: &str) -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, &[(1, 12.0), (2, 12.0)]).await?;
    let rule = |metric: &str, label: &str| Ok::<_, Failure>(MetricRule { rule: "depth=above:5:0s:3s".parse()?, metric: metric.to_owned(), except: [(label.to_owned(), "mail".to_owned())].into(), .. });
    let evaluations = [(rule("jobs", "")?, None, 1), (rule(changed, except)?, service, 2)];
    let mut states = Vec::new();
    for (evaluated, name, second) in evaluations {
        let origin = ServiceIdentity { name: name.map(str::to_owned), ..ServiceIdentity::default() };
        let alerts = store.evaluate_metric(SHOP, &evaluated, &telemetry, &origin, at(second), at(100)).await?;
        store.observe(SHOP, &evaluation("depth", alerts), at(second), &[]).await?;
        states.extend(occurrences(&store, false).await?.into_iter().map(|occurrence| occurrence.state));
    }
    assert_eq!(states, [AlertState::Firing, AlertState::Clear]);
    Ok(())
}

// --- [FILES]

#[tokio::test]
async fn an_incident_continues_in_a_file_whose_alert_table_an_earlier_release_declared() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let path = folder.path().join("checks.sqlite");
    let ([oncall, _], _serving) = Inbox::default().served().await?;
    let destinations = &[oncall];
    assert_matches!(pending(&store).await?.as_slice(), []);
    assert!(!fs_err::exists(&path)?, "reading a store that is absent creates none");
    let began = at(-24) + SignedDuration::from_nanos(5);
    store.observe(SHOP, &availability(AlertState::Firing), began, destinations).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("ALTER TABLE monitoring_occurrence ADD COLUMN note TEXT").execute(&mut file).await?;
    let reopened = MonitoringStore::new(&path);
    let active = occurrences(&reopened, true).await?;
    assert_matches!(&*active, [occurrence] if occurrence.alert == identity("shop", "availability", "cart") && occurrence.opened == began);
    assert_eq!(pending(&reopened).await?, [true]);
    reopened.observe(SHOP, &availability(AlertState::Clear), at(25), destinations).await?;
    assert_eq!(pending(&reopened).await?, [true, false]);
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
    store.observe(SHOP, &availability(AlertState::Firing), at(24), destinations).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("checks.sqlite"))).await?;
    sqlx::raw_sql("CREATE TRIGGER failing BEFORE UPDATE OF receipt ON monitoring_delivery BEGIN SELECT RAISE(ABORT, 'disk full'); END").execute(&mut file).await?;
    let deliveries = store.deliver_to(SHOP, destinations, at(25)).await?;
    assert_matches!(&*deliveries.failures, [failure] if matches!(&failure.source, DeliveryError::Record { outcome: Err(error), .. }
        if matches!(&**error, DeliveryError::Http { status: StatusCode::BAD_REQUEST, reason: Some(reason), .. } if reason.len() <= 4_096)), "the refusal survives a recording failure");
    assert_eq!(pending(&store).await?, [true]);
    sqlx::raw_sql("DROP TRIGGER failing").execute(&mut file).await?;
    receiver.state().reason.clear();
    let refused = store.deliver_to(SHOP, destinations, at(50)).await?;
    assert_matches!(&*refused.failures, [failure] if failure.retry_at.is_none());
    let cart = identity("shop", "availability", "cart");
    assert!(store.accepted(core::slice::from_ref(&cart)).await?.is_empty());
    store.observe(SHOP, &availability(AlertState::Clear), at(51), destinations).await?;
    store.observe(SHOP, &availability(AlertState::Firing), at(52), destinations).await?;
    receiver.state().answer = StatusCode::OK;
    assert_eq!(store.deliver_to(SHOP, destinations, at(53)).await?.accepted, 2);
    assert_eq!(store.accepted(core::slice::from_ref(&cart)).await?, [cart].into());
    Ok(())
}

// --- [SLACK]

#[tokio::test]
async fn takeover_during_a_resend_warning_prevents_a_stale_resend() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unanswered, 1));
    let line = Arc::clone(&requests);
    let receiver = async move || line.call(core::future::ready(Ok("ok")), || StatusCode::SERVICE_UNAVAILABLE).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let replacement = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let targets = [Destination { name: destination.name, receiver: Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?, .. }];
    let first = store.deliver_to(SHOP, &targets, at(2)).await?;
    assert_matches!(first.failures.as_slice(), [failure] if failure.uncertain_part == Some(2));
    let (delayed, completed) = during_resend_warning(store, destination, async |_| replacement.deliver_to(SHOP, &targets, at(200)).await).await?;
    assert_matches!(delayed, Err(StoreError::Displaced { .. }));
    assert_eq!((completed.accepted, requests.met()), (1, 3), "only the new owner can resend part two");
    Ok(())
}

#[tokio::test]
async fn a_silence_between_slack_parts_delays_only_the_unposted_tail() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Held, 0));
    let line = Arc::clone(&requests);
    let receiver = async move || line.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let destinations = slack_alert(&store, &endpoint).await?;
    let mut sending = core::pin::pin!(store.deliver_to(SHOP, &destinations, at(2)));
    assert_matches!(requests.until_killed(sending.as_mut()).await, None);
    let operator = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let silence = operator.silence(SHOP, None, &subject("cart"), at(100), at(2), None).await?;
    requests.release();
    let paused = sending.await?;
    assert_eq!((requests.met(), paused.accepted, paused.failures.len()), (1, 0, 0));
    assert_matches!(deliveries(&store).await?.as_slice(), [pending]
        if (pending.completed_parts, pending.uncertain_part) == (1, None) && is_pending(pending));
    let resumed = store.deliver_to(SHOP, &destinations, silence.until).await?;
    assert_eq!((requests.met(), resumed.accepted), (2, 1));
    Ok(())
}

#[tokio::test]
async fn acknowledging_a_slack_retry_warning_suppresses_the_resend_but_preserves_recovery() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unanswered, 1));
    let line = Arc::clone(&requests);
    let receiver = async move || line.call(core::future::ready(Ok("ok")), || StatusCode::SERVICE_UNAVAILABLE).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let first = store.deliver_to(SHOP, core::slice::from_ref(&destination), at(2)).await?;
    assert_matches!(first.failures.as_slice(), [failure] if failure.uncertain_part == Some(2));
    let operator = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let (paused, acknowledged) = during_resend_warning(store.clone(), destination, async |resend: Resend| operator.acknowledge_alert(&resend.occurrence, at(100)).await).await?;
    assert_eq!(acknowledged.and_then(|occurrence| occurrence.acknowledged), Some(at(100)));
    let paused = paused?;
    assert_eq!((requests.met(), paused.accepted, paused.failures.len()), (2, 0, 0));
    assert_matches!(deliveries(&store).await?.as_slice(), [firing]
        if (firing.completed_parts, firing.uncertain_part) == (1, Some(2)) && matches!(firing.state, DeliveryState::Suppressed { .. }));
    let destinations = [Destination { name: "oncall", receiver: Receiver::slack(endpoint.parse()?, REQUEST_TIMEOUT)?, .. }];
    store.observe(SHOP, &availability(AlertState::Clear), at(101), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(102)).await?;
    assert_eq!((requests.met(), recovery.accepted), (3, 1));
    Ok(())
}

#[tokio::test]
async fn a_late_slack_receipt_cannot_advance_another_senders_delivery() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Held, 0));
    let line = Arc::clone(&requests);
    let receiver = async move || line.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let [destination] = slack_alert(&store, &endpoint).await?;
    let warnings = Mutex::new(Vec::new());
    let warn = |resend: Resend| warnings.lock().push((requests.met(), resend.part));
    let destinations = [Destination { on_resend: &warn, ..destination }];
    let mut late = core::pin::pin!(store.deliver_to(SHOP, &destinations, at(2)));
    assert_matches!(requests.until_killed(late.as_mut()).await, None);
    let replacement = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    let takeover = replacement.deliver_to(SHOP, &destinations, at(100)).await?;
    requests.release();
    let displaced = late.await?;
    assert_matches!(displaced.failures.as_slice(), [failure] if failure.retry_at.is_none()
        && matches!(&failure.source, DeliveryError::Record { outcome: Ok(_), source: StoreError::Displaced { .. } }));
    assert_eq!((takeover.accepted, requests.met(), warnings.lock().as_slice()), (1, 3, [(1, 1)].as_slice()));
    assert_matches!(deliveries(&store).await?.as_slice(), [done]
        if (done.completed_parts, done.uncertain_part) == (2, None) && matches!(done.state, DeliveryState::Accepted { .. }));
    Ok(())
}

#[tokio::test]
async fn a_refused_slack_tail_leaves_a_known_partial_firing_that_still_needs_recovery() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let requests = Arc::new(Line::new(Fault::Unsent, 1));
    let line = Arc::clone(&requests);
    let receiver = async move || line.call(core::future::ready(Ok("ok")), || StatusCode::BAD_REQUEST).await;
    let (endpoint, _serving) = served(Router::new().fallback(receiver)).await?;
    let destinations = slack_alert(&store, &endpoint).await?;
    let attempted = store.deliver_to(SHOP, &destinations, at(2)).await?;
    assert_matches!(&*attempted.failures, [failure] if matches!(failure.source, DeliveryError::Http { status: StatusCode::BAD_REQUEST, .. }) && failure.retry_at.is_none() && failure.uncertain_part.is_none(), "the second part was refused");
    store.observe(SHOP, &availability(AlertState::Clear), at(3), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(4)).await?;
    let status = deliveries(&store).await?;
    assert_matches!(&*status, [firing, end]
        if (firing.completed_parts, firing.uncertain_part, end.firing) == (1, None, false)
            && matches!((&firing.state, &end.state), (DeliveryState::Refused { .. }, DeliveryState::Accepted { .. })), "a partial firing still needs recovery");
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
    let line = Arc::clone(&requests);
    let (endpoint, _serving) = served(Router::new().fallback(async move || {
        let answer = match (silence, line.met()) {
            (None, 1) => Err(StatusCode::BAD_REQUEST),
            _ => Ok("ok"),
        };
        line.call(core::future::ready(answer), || StatusCode::SERVICE_UNAVAILABLE).await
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
    store.observe(SHOP, &availability(AlertState::Clear), at(6), &destinations).await?;
    let recovery = store.deliver_to(SHOP, &destinations, at(100)).await?;
    assert_eq!((recovery.accepted, requests.met()), (1, expected));
    assert_matches!(&*deliveries(&store).await?, [firing, end]
        if (firing.completed_parts, firing.uncertain_part, end.firing) == (0, Some(1), false)
            && matches!((silence, &firing.state), (Some(_), DeliveryState::Suppressed { .. }) | (None, DeliveryState::Refused { .. })) && matches!(end.state, DeliveryState::Accepted { .. }));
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
    let warn = |resend: Resend| warnings.lock().push((requests.lock().len(), resend));
    let [destination] = slack_alert(&store, &endpoint).await?;
    let destinations = [Destination { on_resend: &warn, ..destination }];
    let path = folder.path().join("checks.sqlite");
    if matches!(lost, Lost::Receipt) {
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
        sqlx::raw_sql("CREATE TRIGGER lost BEFORE UPDATE OF receipt ON monitoring_delivery WHEN NEW.completed_parts = 2 AND NEW.attempts = 2 BEGIN SELECT RAISE(ABORT, 'disk full'); END")
            .execute(&mut db)
            .await?;
    }
    let first = line.until_killed(store.deliver_to(SHOP, &destinations, at(2))).await.transpose()?;
    line.release();
    let failures = first.as_ref().map(|report| report.failures.as_slice());
    match lost {
        Lost::Sender => assert_matches!(failures, None, "the sender stopped while waiting for the reply"),
        Lost::Receipt => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Record { outcome: Ok(_), .. }, uncertain_part: Some(2), .. }])),
        Lost::Reply => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Request(_), uncertain_part: Some(2), .. }])),
    }
    drop(store);
    let reopened = MonitoringStore::new(&path);
    let status = deliveries(&reopened).await?;
    let [pending] = status.as_array::<1>().ok_or("expected a single pending Slack delivery")?;
    assert_eq!((pending.completed_parts, pending.uncertain_part), (1, Some(2)), "the last request's reply is missing");
    let throttled = reopened.deliver_to(SHOP, &destinations, at(100)).await?;
    assert_matches!(throttled.failures.as_slice(), [DeliveryFailure { source: DeliveryError::Http { status: StatusCode::TOO_MANY_REQUESTS, .. }, uncertain_part: Some(2), .. }]);
    let concurrent = MonitoringStore::new(&path);
    let (left, right) = tokio::join!(reopened.deliver_to(SHOP, &destinations, at(200)), concurrent.deliver_to(SHOP, &destinations, at(200)));
    assert_eq!(left?.accepted + right?.accepted, 1, "only one sender owns the retry");
    let settled = deliveries(&reopened).await?;
    assert_matches!(settled.as_slice(), [done]
        if (done.completed_parts, done.uncertain_part) == (2, None) && matches!(done.state, DeliveryState::Accepted { .. }), "both parts confirmed");
    let duplicate = Resend { delivery: pending.delivery.clone(), occurrence: pending.occurrence.clone(), receiver: pending.receiver.clone(), part: 2 };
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
    for (state, second) in [(AlertState::Firing, 24), (AlertState::Clear, 25)] {
        store.observe(SHOP, &availability(state), at(second), destinations).await?;
    }
    let owed = deliveries(&store).await?.into_iter().map(|delivery| delivery.delivery).collect::<Vec<_>>();
    receiver.state().answer = StatusCode::SERVICE_UNAVAILABLE;
    store.deliver_to(SHOP, destinations, at(26)).await?;
    let ([replacement, _], _replacement) = Inbox::default().served().await?;
    assert_eq!(store.deliver_to(SHOP, &[replacement], at(40)).await?.accepted, 0);
    receiver.state().answer = StatusCode::OK;
    let (one, other) = tokio::join!(store.deliver_to(SHOP, destinations, at(40)), store.deliver_to(SHOP, destinations, at(40)));
    assert!(one?.failures.is_empty() && other?.failures.is_empty());
    let ReceiverState { keys, notifications, .. } = mem::take(&mut *receiver.state());
    assert_eq!(keys, notifications.iter().map(|notification| notification.delivery.clone()).collect::<Vec<_>>(), "the header names the notification");
    assert_eq!((keys.first(), keys.iter().unique().collect::<Vec<_>>()), (owed.first(), owed.iter().collect()), "the one whose answer was lost comes first and again");
    assert!(notifications.last().is_some_and(|notification| !notification.firing) && pending(&store).await?.is_empty(), "the end is told last");
    Ok(())
}

// --- [PROBES]

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    store.retain_checks(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| store.record_check(&Check { probe, endpoint: String::new(), started: at(second), .. }).await;
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    store.observe(SHOP, &evaluation("availability", [Alert { subject: cart.into(), ..alert("availability", "cart", AlertState::Firing) }]), at(15), &[]).await?;
    record(ship, 100).await?;
    let everything = Timestamp::UNIX_EPOCH..at(200);
    let recorded = async |probe| Ok::<_, Failure>(store.results(probe, everything.clone()).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((recorded(cart).await?, recorded(mail).await?, recorded(ship).await?), (vec![20], vec![], vec![100]));
    record(mail, 110).await?;
    assert_eq!((recorded(cart).await?, recorded(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = at(600);
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some(StatusCode::SERVICE_UNAVAILABLE)), (cart, 540, None), (mail, 420, None), (cart, 600, Some(StatusCode::BAD_GATEWAY))] {
        let failure = failure.map(|status| probes::Failure { kind: FailureKind::Status(status), message: String::new() });
        store.record_check(&Check { probe, endpoint: String::new(), started: at(second), failure, .. }).await?;
    }
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.state), (Availability { available: 1, failed: 1, unobserved: 1 }, AlertState::Undetermined));

    store.retain_checks(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, at(601), end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
