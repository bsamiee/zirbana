use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, error::Error, net::SocketAddr, num::NonZero, pin::pin, time::Duration};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use rustix::process::{Pid, kill_process};
use serde::Deserialize;
use serde_json::{Value, json};
use strum::VariantArray;
use sysexits::ExitCode;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use zirbana::monitoring::DefaultAlert;
use zirbana_faults::wire::served;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, DeliveryState, Evaluation, Notification, Occurrence, Recipient, Severity};
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_telemetry::storage::{Database, Query, Sample, SeriesFilter, StoreError, StoredSeries};
use zirbana_telemetry::{Batch, Protocol, ServiceIdentity, Signal, TelemetryStore};

use super::{CommandOutput, PROBE, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const HISTORY: &str = "observations.sqlite3";
const MACHINE: &str = "web";
const FAST: &str = "--alert=fast=0.1:1m:1m";

async fn telemetry<'argument>(project: &Project, arguments: impl IntoIterator<Item = &'argument str>) -> io::Result<CommandOutput> {
    Command::from(project.probing(arguments)).args(["--every", "1s", "--history", HISTORY]).kill_on_drop(true).output().await.map(CommandOutput::from)
}

async fn failed_probe(project: &Project, endpoint: &str) -> Result<MonitoringStore, Box<dyn Error>> {
    let probed = telemetry(project, ["probe", endpoint]).await?;
    let store = MonitoringStore::new(&project.path(HISTORY));
    let recorded = store.results(PROBE, Timestamp::UNIX_EPOCH..Timestamp::MAX).await?.into_iter().exactly_one().map_err(|_| "expected one probe result")?;
    assert_eq!((probed.status, recorded.failure), (Ok(ExitCode::Unavailable), Some(FailureKind::Status(StatusCode::METHOD_NOT_ALLOWED))), "{probed:?}");
    store.record_checks(PROBE, [CheckResult { started: recorded.started - SignedDuration::from_secs(1), ..recorded }]).await?;
    Ok(store)
}

async fn receiving(response: StatusCode) -> io::Result<(String, Receiver<Notification>, JoinSet<io::Result<()>>)> {
    let (sender, received) = channel();
    let kept = async move |Json(notification): Json<Notification>| sender.send(notification).map(|()| response).map_err(|_| StatusCode::GONE);
    let (endpoint, serving) = served(Router::new().route("/alerts", post(kept))).await?;
    Ok((format!("{endpoint}/alerts"), received, serving))
}

async fn evaluate(project: &Project, objective: &str, receiver: &str, alert: Option<&str>) -> io::Result<CommandOutput> {
    let stated = ["slo", objective, "--target", "0.9", "--window", "1m", "--webhook", receiver];
    telemetry(project, stated.into_iter().chain(alert)).await
}

// --- [MONITORS]

fn collection(host: &str, at: Timestamp, container: &str, is_sampled: bool) -> Result<Batch, Box<dyn Error>> {
    let reading = |source: &str, id: Option<&str>, value: f64| {
        let resource = [("service.namespace", PROBE.namespace), ("deployment.environment.name", PROBE.environment), ("host.name", host), ("collection.source", source)];
        let attributes = resource.into_iter().chain(id.map(|id| ("container.id", id))).map(|(key, text)| json!({ "key": key, "value": { "stringValue": text } })).collect::<Vec<_>>();
        let points = [json!({ "timeUnixNano": at.as_nanosecond().to_string(), "asDouble": value })];
        json!({ "resource": { "attributes": attributes }, "scopeMetrics": [{ "metrics": [{ "name": "collection.success", "unit": "1", "gauge": { "dataPoints": points } }] }] })
    };
    let request = json!({ "resourceMetrics": [reading("host", None, 1.0), reading("container-usage", Some(container), f64::from(u8::from(is_sampled)))] });
    Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?).map_err(|error| -> Box<dyn Error> { error })
}

fn answers(counted: impl IntoIterator<Item = (Timestamp, u64, u64)>) -> Result<Batch, Box<dyn Error>> {
    let named = |(key, text): (&str, &str)| json!({ "key": key, "value": { "stringValue": text } });
    let route = [("service.name", "ingress"), ("server.address", "shop.example.com"), ("http.route", "/"), ("route.target", "app:shop/process:web")];
    let resource = [("service.namespace", PROBE.namespace), ("deployment.environment.name", PROBE.environment), ("host.name", MACHINE)].into_iter().chain(route).map(named).collect::<Vec<_>>();
    let points = counted.into_iter().map(|(at, fast, slow)| {
        json!({
            "attributes": [{ "key": "http.response.status_code", "value": { "intValue": "200" } }], "startTimeUnixNano": "1", "timeUnixNano": at.as_nanosecond().to_string(),
            "count": (fast + slow).to_string(), "bucketCounts": [fast.to_string(), slow.to_string(), "0"], "explicitBounds": [0.3, 1.0]
        })
    });
    let histogram = json!({ "aggregationTemporality": 2, "dataPoints": points.collect::<Vec<_>>() });
    let metric = json!({ "name": "http.server.request.duration", "unit": "s", "histogram": histogram });
    let request = json!({ "resourceMetrics": [{ "resource": { "attributes": resource }, "scopeMetrics": [{ "metrics": [metric] }] }] });
    Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?).map_err(|error| -> Box<dyn Error> { error })
}

fn paging(endpoint: &str, webhook: &str, window: &str, ahead: &[&str]) -> Value {
    let alert = json!({ "name": "fast", "budget": 0.1, "short": window, "long": window });
    json!({
        "turns": { "judging": ahead, "probing": ahead },
        "receivers": { "declaration": [{ "name": "ops", "transport": { "alertWebhook": { "endpoint": webhook } }, "timeout": "5s" }], "secrets": {} },
        "objectives": [{ "name": "uptime", "of": { "probe": { "endpoint": endpoint, "every": "1s" } }, "target": 0.9, "window": "1m", "alerts": [alert] }]
    })
}

fn sharing(host: &str, stores: &[(&str, SocketAddr)], project: &Project) -> Value {
    let stores = stores.iter().map(|(host, listen)| json!({ "on": format!("machine:{host}"), "listen": listen, "endpoint": format!("http://{listen}") })).collect::<Vec<_>>();
    let sources = json!({ "servers": { "instances": {} }, "queues": [], "hosted": {}, "daemons": { "home": project.path(""), "login": null, "services": [] }, "routes": [], "endpoints": [] });
    json!({ "host": host, "stores": stores, "collecting": { "keep": {}, "forwarding": null, "sources": sources } })
}

fn monitor(project: &Project, period: Duration, shared: &Value, alerting: &Value) -> io::Result<Child> {
    let merged = |base: &Value, changes: &Value| [base, changes].into_iter().filter_map(Value::as_object).flatten().map(|(name, value)| (name.clone(), value.clone())).collect::<Value>();
    let idle = json!({
        "turns": { "judging": [], "probing": [] }, "definitions": ["metrics", "machines"], "measurements": null, "accept_within": period, "retain": period, "defaults": DefaultAlert::VARIANTS,
        "rules": [], "receivers": { "declaration": [], "secrets": {} }, "routes": [], "objectives": [], "report": null
    });
    let alone = json!({
        "backend": PROBE.namespace, "environment": PROBE.environment, "host": MACHINE, "database": project.path(HISTORY), "period": period, "stores": [], "collecting": null,
        "alerting": merged(&idle, alerting)
    });
    let settings = merged(&alone, shared);
    let path = project.path("monitor.json");
    fs_err::write(&path, settings.to_string())?;
    Command::from(project.engine(&["internal", "maintain", "monitor"])).arg(path).kill_on_drop(true).spawn()
}

fn evaluations(telemetry: &TelemetryStore) -> impl Stream<Item = Result<StoredSeries, StoreError>> {
    let reports = telemetry.follow(Query::from(SeriesFilter { metric: Some("monitoring.success".to_owned()), ..SeriesFilter::default() }));
    reports.map_ok(|page| stream::iter(page.records).map(Ok::<_, StoreError>)).try_flatten()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[tokio::test]
async fn a_rejected_machine_batch_records_the_failed_attempt_at_its_original_time() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Attempt {
        observed: Timestamp,
    }
    #[derive(Deserialize)]
    struct Machine {
        host: Attempt,
    }
    #[derive(Deserialize)]
    struct Report {
        machines: BTreeMap<String, Machine>,
    }

    let project = Project::declaring(&json!({}))?;
    let path = project.path(HISTORY);
    let store = TelemetryStore::new(&path);
    store.expire(Timestamp::now()).await?;
    sqlx::raw_sql(
        "CREATE TRIGGER reject_multiple_sources BEFORE INSERT ON telemetry_source
         WHEN NEW.position > 0 AND (SELECT signal FROM telemetry_batch WHERE sequence = NEW.batch) = 'metrics'
         BEGIN SELECT RAISE(ABORT, 'storage full'); END",
    )
    .execute(Database::new(&path, "").writer().await?)
    .await?;
    let answer = Command::from(project.engine(&["metrics", "--retain", "--history", HISTORY, "--json"])).kill_on_drop(true).output().await?;
    let report = CommandOutput::from(answer).report::<Report>(ExitCode::Unavailable)?;
    let (host, machine) = report.machines.into_iter().exactly_one().map_err(|_| "expected a local machine sample")?;
    let origin = ServiceIdentity { host: Some(host), ..ServiceIdentity::default() };
    let query = Query { origin, filter: SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() }, ..Query::default() };
    let marker = store.read(&query, Timestamp::now()).await?.records.into_iter().exactly_one().map_err(|_| "expected one retained machine attempt")?;
    let source = marker.resource.get("collection.source").and_then(Value::as_str);
    assert_matches!((source, marker.samples.as_slice()), (Some("host"), [Sample { at, value: Some(0.0), .. }]) if *at == machine.host.observed, "{marker:?}");
    Ok(())
}

#[rstest]
#[case::too_early(StatusCode::TOO_EARLY, ExitCode::TempFail, true)]
#[case::failed_precondition(StatusCode::PRECONDITION_FAILED, ExitCode::DataErr, false)]
#[tokio::test]
async fn a_webhook_failure_reports_whether_delivery_will_retry(#[case] status: StatusCode, #[case] exit: ExitCode, #[case] retry: bool) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (endpoint, calls, _serving) = receiving(status).await?;
    let store = failed_probe(&project, &endpoint).await?;
    let answer = evaluate(&project, "pages", &endpoint, Some(FAST)).await?;
    let sent = calls.try_iter().exactly_one().map_err(|_| "expected one notification")?;
    let alerts = store.history(false, None, NonZero::<u32>::MAX, Timestamp::now()).await?.alerts;
    let Recipient { firing: delivery, .. } = alerts.into_iter().flat_map(|alert| alert.recipients.into_values()).exactly_one().map_err(|_| "expected one webhook delivery")?;
    let will_retry = delivery.state == DeliveryState::Pending;
    assert_eq!((delivery.id, answer.status, will_retry), (sent.delivery, Ok(exit), retry), "{answer:?} {delivery:?}");
    Ok(())
}

#[tokio::test]
async fn an_objective_without_rules_ends_its_own_alert_and_none_of_another_over_the_same_probe() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let ((phone, calls, _ringing), (desk, tickets, _filing)) = (receiving(StatusCode::OK).await?, receiving(StatusCode::OK).await?);
    failed_probe(&project, &phone).await?;
    for (objective, receiver, alert) in [("pages", &phone, Some(FAST)), ("tickets", &desk, Some(FAST)), ("tickets", &desk, None)] {
        let answer = evaluate(&project, objective, receiver, alert).await?;
        assert_eq!(answer.status, Ok(ExitCode::Ok), "{objective} with {alert:?}: {}", answer.stderr);
    }
    let told = |received: &Receiver<Notification>| received.try_iter().map(|sent| (sent.alert.rule, sent.firing)).collect::<Vec<_>>();
    let fast = |is_firing: bool| ("fast".to_owned(), is_firing);
    assert_eq!((told(&calls), told(&tickets)), (vec![fast(true)], vec![fast(true), fast(false)]));
    Ok(())
}

// --- [SERVICE]

#[rstest]
#[case::former_container_failed(false, true, 1.0)]
#[case::present_container_failed(true, false, 0.0)]
#[tokio::test]
async fn a_monitor_is_healthy_by_the_latest_sample_of_a_machine(#[case] former: bool, #[case] present: bool, #[case] health: f64) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let telemetry = TelemetryStore::new(&project.path(HISTORY));
    let now = Timestamp::now();
    for (age, container, is_sampled) in [(20, "former", former), (10, "present", present)] {
        let at = now - SignedDuration::from_secs(age);
        telemetry.record(&collection(MACHINE, at, container, is_sampled)?, at, None, &[]).await?;
    }
    let _monitor = monitor(&project, Duration::from_mins(1), &json!({}), &json!({ "measurements": { "hosts": [MACHINE], "scrapes": [] } }))?;
    let worker = timeout(Duration::from_secs(20), pin!(evaluations(&telemetry)).next()).await?.ok_or("the monitor recorded no health")??;
    assert_eq!(worker.samples.last().and_then(|sample| sample.value), Some(health), "{worker:?}");
    Ok(())
}

#[rstest]
#[case::lost(false, &[("machine-silent", Some("db"))])]
#[case::switched_off(true, &[])]
#[tokio::test]
async fn a_silent_machine_is_an_alert_of_its_own_unless_it_was_switched_off_and_the_monitor_stays_healthy(
    #[case] is_off: bool,
    #[case] expected: &[(&str, Option<&str>)],
) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (now, minute) = (Timestamp::now(), Duration::from_mins(1));
    let off = is_off.then_some(("db", now)).into_iter().collect::<BTreeMap<_, _>>();
    fs_err::write(project.path("machines.json"), json!({ "through": now, "waiting": {}, "reached": [], "off": off }).to_string())?;
    let history = project.path(HISTORY);
    let telemetry = TelemetryStore::new(&history);
    let sampled = now - SignedDuration::from_mins(6);
    telemetry.record(&collection("db", sampled, "app", true)?, sampled, None, &[]).await?;
    let store = MonitoringStore::new(&history);
    let subject = [("host.name", "db"), ("metric", "collection.success")].map(|(label, value)| (label.to_owned(), value.to_owned())).into();
    let seen = json!({ "threshold": { "absent": { "held": 5 * minute } }, "latest": [now - SignedDuration::from_mins(6), 1.0] });
    let known = Alert { rule: "sampled".to_owned(), subject, state: AlertState::Clear, severity: Severity::Warning, since: None, evidence: seen };
    let evaluation = Evaluation { rules: ["sampled".to_owned()].into(), alerts: vec![known], coverage: Coverage::default() };
    store.observe(&format!("{}/{}/monitor/metrics", PROBE.namespace, PROBE.environment), &evaluation, now - SignedDuration::from_mins(5), &[]).await?;
    let changes = json!({ "measurements": { "hosts": ["db", MACHINE], "scrapes": [] }, "rules": [{ "rule": "sampled=absent:5m", "metric": "collection.success" }] });
    let _monitor = monitor(&project, Duration::from_secs(1), &json!({}), &changes)?;
    let sampling = async {
        loop {
            let at = Timestamp::now();
            telemetry.record(&collection(MACHINE, at, "app", true)?, at, None, &[]).await?;
            sleep(Duration::from_millis(500)).await;
        }
    };
    let reported = tokio::select! {
        ended = sampling => return ended,
        reported = timeout(Duration::from_secs(30), evaluations(&telemetry).take(9).try_collect::<Vec<_>>()) => reported??,
    };
    let worker = reported.last().ok_or("the monitor recorded no health")?;
    let alerts = store.history(true, None, NonZero::<u32>::MAX, Timestamp::now()).await?.alerts;
    let open = alerts.iter().map(|alert| (alert.alert.rule.as_str(), alert.alert.subject.get("host.name").map(String::as_str))).collect::<Vec<_>>();
    assert_eq!((worker.samples.last().and_then(|sample| sample.value), &*open), (Some(1.0), expected), "{alerts:?}");
    Ok(())
}

#[rstest]
#[case::within_the_objective(200.0, &[])]
#[case::beyond_it(400.0, &["recovery-point-late"])]
#[tokio::test]
async fn changes_that_no_archive_holds_in_time_are_an_alert(#[case] age: f64, #[case] expected: &[&str]) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (history, now) = (project.path(HISTORY), Timestamp::now());
    let telemetry = TelemetryStore::new(&history);
    let resource = [("service.namespace", PROBE.namespace), ("deployment.environment.name", PROBE.environment), ("host.name", MACHINE), ("service.name", "main")];
    let attributes = resource.map(|(key, text)| json!({ "key": key, "value": { "stringValue": text } }));
    let points = json!([{ "timeUnixNano": now.as_nanosecond().to_string(), "asDouble": age }]);
    let metric = json!({ "name": "postgresql.archiver.recovery_point.age", "unit": "s", "gauge": { "dataPoints": points } });
    let request = json!({ "resourceMetrics": [{ "resource": { "attributes": attributes }, "scopeMetrics": [{ "metrics": [metric] }] }] });
    let archived = Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?).map_err(|error| -> Box<dyn Error> { error })?;
    telemetry.record(&archived, now, None, &[]).await?;
    telemetry.record(&collection(MACHINE, now, "app", true)?, now, None, &[]).await?;
    let changes = json!({ "measurements": { "hosts": [MACHINE], "scrapes": [] }, "recovery_point": Duration::from_mins(5) });
    let _monitor = monitor(&project, Duration::from_mins(1), &json!({}), &changes)?;
    timeout(Duration::from_secs(20), pin!(evaluations(&telemetry)).next()).await?.ok_or("the monitor recorded no health")??;
    let alerts = MonitoringStore::new(&history).history(true, None, NonZero::<u32>::MAX, Timestamp::now()).await?.alerts;
    assert_eq!(alerts.iter().map(|alert| alert.alert.rule.as_str()).collect::<Vec<_>>(), expected, "{alerts:?}");
    Ok(())
}

#[tokio::test]
async fn a_running_monitor_sends_an_alert_and_its_retry_before_the_next_evaluation() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (sender, mut notifications) = unbounded_channel();
    let is_ready = Arc::new(AtomicBool::new(false));
    let answer = async move |Json(notification): Json<Notification>| {
        drop(sender.send(notification));
        if is_ready.swap(true, Ordering::Relaxed) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE }
    };
    let (endpoint, _serving) = served(Router::new().route("/alerts", post(answer))).await?;
    let _monitor = monitor(&project, Duration::from_hours(1), &json!({}), &paging(&format!("{endpoint}/alerts"), &format!("{endpoint}/alerts"), "1m", &[]))?;
    let mut next = async || Ok::<_, Box<dyn Error>>(timeout(Duration::from_secs(20), notifications.recv()).await?.ok_or("the receiver ended")?);
    let (first, retry) = (next().await?, next().await?);
    assert_eq!((first.alert.rule.as_str(), first.firing, &retry), ("fast", true, &first));
    Ok(())
}

#[tokio::test]
async fn a_taken_port_keeps_a_monitor_from_receiving_but_no_alert_from_being_sent() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (sender, mut notifications) = unbounded_channel();
    let answer = async move |Json(notification): Json<Notification>| drop(sender.send(notification));
    let (endpoint, _serving) = served(Router::new().route("/alerts", post(answer))).await?;
    let taken = TcpListener::bind("127.0.0.1:0").await?;
    let listen = taken.local_addr()?;
    let endpoint = format!("{endpoint}/alerts");
    let _monitor = monitor(&project, Duration::from_hours(1), &sharing(MACHINE, &[(MACHINE, listen)], &project), &paging(&endpoint, &endpoint, "1m", &[]))?;
    let first = timeout(Duration::from_secs(20), notifications.recv()).await?.ok_or("the receiver ended")?;
    assert_eq!((first.alert.rule.as_str(), first.firing), ("fast", true));
    drop(taken);
    let received = async {
        while TcpStream::connect(listen).await.is_err() {
            sleep(Duration::from_millis(100)).await;
        }
    };
    Ok(timeout(Duration::from_secs(20), received).await?)
}

#[tokio::test]
async fn an_alert_of_a_lost_monitor_is_ended_by_the_next_one_and_told_once() -> Result<(), Box<dyn Error>> {
    let (first, next) = (Project::new(&[])?, Project::new(&[])?);
    let (sender, mut notifications) = unbounded_channel();
    let is_up = Arc::new(AtomicBool::new(false));
    let is_answering = Arc::clone(&is_up);
    let page = get(async move || if is_answering.load(Ordering::Relaxed) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE });
    let alerts = post(async move |Json(notification): Json<Notification>| drop(sender.send(notification)));
    let (site, _serving) = served(Router::new().route("/", page).route("/alerts", alerts)).await?;
    let mut told = async || Ok::<_, Box<dyn Error>>(timeout(Duration::from_secs(60), notifications.recv()).await?.ok_or("the receiver ended")?);

    let reserved = [TcpListener::bind("127.0.0.1:0").await?, TcpListener::bind("127.0.0.1:0").await?];
    let [east, west] = [reserved[0].local_addr()?, reserved[1].local_addr()?];
    drop(reserved);
    let stores = [("east", east), ("west", west)];
    let watching = |ahead: &[&str]| paging(&site, &format!("{site}/alerts"), "10s", ahead);
    let mut lost = monitor(&first, Duration::from_hours(1), &sharing("east", &stores, &first), &watching(&[]))?;
    let _next = monitor(&next, Duration::from_hours(1), &sharing("west", &stores, &next), &watching(&["east"]))?;
    let opened = told().await?;
    let known = MonitoringStore::new(&next.path(HISTORY));
    let taught = async {
        let is_told = |alert: &Occurrence| alert.recipients.values().any(|recipient| recipient.firing.state == DeliveryState::Accepted);
        while !known.history(true, None, NonZero::<u32>::MAX, Timestamp::now()).await?.alerts.iter().any(is_told) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, StoreError>(())
    };
    timeout(Duration::from_secs(60), taught).await??;

    lost.kill().await?;
    is_up.store(true, Ordering::Relaxed);
    let ended = told().await?;
    assert_eq!((opened.firing, ended.firing, ended.occurrence), (true, false, opened.occurrence), "{opened:?} {ended:?}");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_requests_counts_the_slow_ones_of_each_period() -> Result<(), Box<dyn Error>> {
    const MINUTE: i64 = 60;
    let project = Project::new(&[])?;
    let (sender, mut notifications) = unbounded_channel();
    let answer = async move |Json(notification): Json<Notification>| drop(sender.send(notification));
    let (endpoint, _serving) = served(Router::new().route("/alerts", post(answer))).await?;
    let now = Timestamp::now();
    let minute = Timestamp::from_second(now.as_second().div_euclid(MINUTE) * MINUTE)?;
    let counted = (1..=10).scan((0, 0), |(fast, slow), passed| {
        let late = if passed > 5 { 50 } else { 0 };
        (*fast, *slow) = (*fast + 100 - late, *slow + late);
        Some((minute - SignedDuration::from_secs((10 - passed) * MINUTE + MINUTE / 2), *fast, *slow))
    });
    TelemetryStore::new(&project.path(HISTORY)).record(&answers(counted)?, now, None, &[]).await?;

    let webhook = format!("{endpoint}/alerts");
    let mut alerting = paging(&webhook, &webhook, "1m", &[]);
    let slow = json!({ "name": "slow", "budget": 0.1, "short": "2m", "long": "5m" });
    alerting["objectives"] = json!([{ "name": "answers", "of": { "requests": { "to": "app:shop/process:web", "within": "300ms" } }, "target": 0.9, "window": "10m", "alerts": [slow] }]);
    let _monitor = monitor(&project, Duration::from_mins(1), &json!({}), &alerting)?;
    let told = timeout(Duration::from_secs(20), notifications.recv()).await?.ok_or("the receiver ended")?;
    let identity = ProbeIdentity { name: "answers", location: MACHINE, ..PROBE };
    let recorded = MonitoringStore::new(&project.path(HISTORY)).results(identity, minute - SignedDuration::from_mins(7)..minute - SignedDuration::from_mins(3)).await?;
    let recorded = recorded.into_iter().map(|result| (result.requests, result.failed, result.failure)).collect::<Vec<_>>();
    let late = Some(FailureKind::Late);
    assert_eq!((told.alert.rule.as_str(), told.firing), ("slow", true));
    assert_eq!(recorded, [(100, 0, None), (100, 0, None), (100, 50, late), (100, 50, late)]);
    Ok(())
}

#[tokio::test]
async fn a_monitor_whose_objective_probes_ends_as_soon_as_it_is_told_to() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (sender, mut probes) = unbounded_channel();
    let answer = get(async move || sender.send(()).map_err(|_| StatusCode::GONE));
    let (endpoint, _serving) = served(Router::new().route("/", answer)).await?;
    let mut monitor = monitor(&project, Duration::from_hours(1), &json!({}), &paging(&endpoint, &endpoint, "1m", &[]))?;
    timeout(Duration::from_secs(20), probes.recv()).await?.ok_or("the endpoint ended")?;
    let pid = monitor.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the monitor ended by itself")?;
    kill_process(pid, rustix::process::Signal::TERM)?;
    let ended = timeout(Duration::from_secs(5), monitor.wait()).await??;
    assert!(ended.success(), "{ended}");
    Ok(())
}

#[tokio::test]
async fn a_store_ends_the_alert_of_a_lost_machine_that_probed_the_routes() -> Result<(), Box<dyn Error>> {
    let (store, outside) = (Project::new(&[])?, Project::new(&[])?);
    let (sender, mut notifications) = unbounded_channel();
    let is_up = Arc::new(AtomicBool::new(false));
    let is_answering = Arc::clone(&is_up);
    let page = get(async move || if is_answering.load(Ordering::Relaxed) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE });
    let alerts = post(async move |Json(notification): Json<Notification>| drop(sender.send(notification)));
    let (site, _serving) = served(Router::new().route("/", page).route("/alerts", alerts)).await?;
    let mut told = async || loop {
        let notification = timeout(Duration::from_secs(60), notifications.recv()).await?.ok_or("the receiver ended")?;
        if notification.alert.rule == "route-unreachable" {
            break Ok::<_, Box<dyn Error>>(notification);
        }
    };

    let reserved = TcpListener::bind("127.0.0.1:0").await?;
    let stores = [("east", reserved.local_addr()?)];
    drop(reserved);
    let routes = json!([{ "endpoint": site, "target": "app:shop/process:web", "question": "Page" }]);
    let judging = json!({
        "turns": { "judging": [], "probing": ["outside"] }, "measurements": { "hosts": ["east", "outside"], "scrapes": [] }, "definitions": ["metrics", "machines", "routes"], "routes": routes,
        "receivers": paging(&site, &format!("{site}/alerts"), "1m", &[])["receivers"]
    });
    let (period, now) = (Duration::from_secs(5), Timestamp::now());
    TelemetryStore::new(&store.path(HISTORY)).record(&collection("outside", now, "app", true)?, now, None, &[]).await?;
    let _store = monitor(&store, period, &sharing("east", &stores, &store), &judging)?;
    let mut lost = monitor(&outside, period, &sharing("outside", &stores, &outside), &json!({ "turns": { "probing": [] }, "routes": routes }))?;
    let opened = told().await?;
    assert_eq!(opened.notice.evidence.pointer("/probe/location"), Some(&json!("outside")), "{opened:?}");
    lost.kill().await?;
    is_up.store(true, Ordering::Relaxed);
    let ended = told().await?;
    assert_eq!((opened.firing, ended.firing, ended.occurrence), (true, false, opened.occurrence), "{opened:?} {ended:?}");
    Ok(())
}
