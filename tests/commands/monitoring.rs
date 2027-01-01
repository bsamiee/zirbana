use core::sync::atomic::{AtomicU16, Ordering};
use core::{assert_matches, iter, net::SocketAddr, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::net;
use std::path::Path;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    Backend, BurnRate, Collection, ContinuousArchiving, Environment, Exposure, Machine, Objective, Process, alert, alert_receiver, alert_webhook, app, backend, backups, collection, environment,
    external_zone, ingress, machine, monitoring, node, objective, observation_store, probe, requests, route, s3_compatible, ssh,
};
use zirbana_deployment::Context;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::observation::metrics::{Daemons, Sources};
use zirbana_deployment::observation::monitoring::Monitor;
use zirbana_faults::wire::served;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, DeliveryState, Evaluation, Notification, Occurrence, Severity};
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::document;
use zirbana_telemetry::storage::{Database, Query, Sample, SeriesFilter, StoreError, StoredSeries};
use zirbana_telemetry::{Batch, Protocol, ServiceIdentity, TelemetryStore};

use super::{Invocation, PROBE, Project, Running, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const HISTORY: &str = "observations.sqlite3";
const MACHINE: &str = "web";
const FAST: &str = "--alert=fast=0.1:1m:1m";
const TAKEOVER: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

struct Site {
    address: String,
    page: Arc<AtomicU16>,
    notifications: UnboundedReceiver<Notification>,
    _serving: JoinSet<io::Result<()>>,
}

impl Site {
    async fn down(first_answer: StatusCode) -> io::Result<Self> {
        let (sender, notifications) = unbounded_channel();
        let [page, answer] = [StatusCode::SERVICE_UNAVAILABLE, first_answer].map(|status| Arc::new(AtomicU16::new(status.as_u16())));
        let shown = Arc::clone(&page);
        let receiving = async move |Json(notification): Json<Notification>| {
            drop(sender.send(notification));
            StatusCode::from_u16(answer.swap(StatusCode::OK.as_u16(), Ordering::Relaxed)).unwrap_or_default()
        };
        let router = Router::new().route("/", get(async move || StatusCode::from_u16(shown.load(Ordering::Relaxed)).unwrap_or_default())).route("/alerts", post(receiving));
        let (address, serving) = served(router).await?;
        Ok(Self { address, page, notifications, _serving: serving })
    }

    fn alerts(&self) -> String { format!("{}/alerts", self.address) }

    fn recover(&self) { self.page.store(StatusCode::OK.as_u16(), Ordering::Relaxed); }

    async fn told(&mut self, rule: &str) -> Outcome<Notification> {
        let telling = async {
            loop {
                match self.notifications.recv().await {
                    Some(notification) if notification.alert.rule != rule => (),
                    told => break told,
                }
            }
        };
        Ok(timeout(TAKEOVER, telling).await?.ok_or("the receiver has ended")?)
    }

    fn received(&mut self) -> Vec<Notification> { iter::from_fn(|| self.notifications.try_recv().ok()).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn evaluated(telemetry: &TelemetryStore, count: usize) -> io::Result<StoredSeries> {
    let reports = telemetry.follow(Query::from(SeriesFilter { metric: Some("monitoring.success".to_owned()), ..SeriesFilter::default() }));
    let reports = reports.map_ok(|page| stream::iter(page.records).map(Ok::<_, StoreError>)).try_flatten().take(count);
    reports.try_collect::<Vec<_>>().await.map_err(io::Error::other)?.pop().ok_or_else(|| ErrorKind::UnexpectedEof.into())
}

async fn alerts(store: &MonitoringStore) -> Result<Vec<Occurrence>, StoreError> { Ok(store.history(true, None, NonZero::<u32>::MAX, Timestamp::now()).await?.alerts) }

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [COMMANDS]

fn telemetry(project: &Project, arguments: &[&str]) -> Command { project.probing(&[arguments, &["--every", "1s", "--history", HISTORY]].concat()) }

fn evaluation(project: &Project, objective: &str, receiver: &Site, alert: Option<&str>) -> Command {
    telemetry(project, &[&["slo", objective, "--target", "0.9", "--window", "1m", "--webhook", &receiver.alerts()], alert.as_slice()].concat())
}

async fn failed_probe(project: &Project, site: &Site) -> Outcome<MonitoringStore> {
    let probed = telemetry(project, &["probe", &site.address]).within(WITHIN).await?;
    let store = MonitoringStore::new(&project.path(HISTORY));
    let recorded = store.results(PROBE, Timestamp::UNIX_EPOCH..Timestamp::MAX).await?.into_iter().exactly_one().map_err(|_| "expected one probe result")?;
    assert_eq!((ExitCode::try_from(probed.status)?, recorded.failure), (ExitCode::Unavailable, Some(FailureKind::Status(StatusCode::SERVICE_UNAVAILABLE))), "{probed:?}");
    store.record_checks(PROBE, [CheckResult { started: recorded.started - SignedDuration::from_secs(1), ..recorded }]).await?;
    Ok(store)
}

// --- [SIGNALS]

fn reported<'attribute>(resources: impl IntoIterator<Item = (Vec<(&'attribute str, &'attribute str)>, Value)>) -> Outcome<Batch> {
    let named = |(key, text): (&str, &str)| json!({ "key": key, "value": { "stringValue": text } });
    let groups = resources.into_iter().map(|(attributes, metric)| {
        let identity = [("service.namespace", PROBE.namespace), ("deployment.environment.name", PROBE.environment)];
        json!({ "resource": { "attributes": iter::chain(identity, attributes).map(named).collect::<Value>() }, "scopeMetrics": [{ "metrics": [metric] }] })
    });
    let request = json!({ "resourceMetrics": groups.collect::<Value>() });
    Batch::decode(zirbana_telemetry::Signal::Metrics, Protocol::HttpJson, request.to_string().as_bytes()).map_err(|error| -> Box<dyn core::error::Error> { error })
}

fn gauge(name: &str, unit: &str, at: Timestamp, value: f64) -> Value {
    json!({ "name": name, "unit": unit, "gauge": { "dataPoints": [{ "timeUnixNano": at.as_nanosecond().to_string(), "asDouble": value }] } })
}

fn collected(host: &str, at: Timestamp, (container, success): (&str, f64)) -> Outcome<Batch> {
    let sampled = |success| gauge("collection.success", "1", at, success);
    let usage = vec![("host.name", host), ("collection.source", "container-usage"), ("container.id", container)];
    reported([(vec![("host.name", host), ("collection.source", "host")], sampled(1.0)), (usage, sampled(success))])
}

// --- [MONITORS]

fn unused_addresses<const COUNT: usize>() -> io::Result<[SocketAddr; COUNT]> {
    let reserved = [(); COUNT].try_map(|()| net::TcpListener::bind("127.0.0.1:0"))?;
    reserved.each_ref().try_map(net::TcpListener::local_addr)
}

fn host(name: &str) -> Machine { machine(name, ssh(format!("{name}.example.net"))) }
fn watched(production: Environment) -> Backend { backend(PROBE.namespace).environments(production) }
fn receiving(site: &Site) -> Environment { environment(PROBE.environment).receivers(alert_receiver("ops", alert_webhook(site.alerts())).timeout("5s")) }
fn uptime(site: &Site, window: &str) -> Objective { objective("uptime", probe(&site.address, "1s"), 0.9, "1m").alerts(BurnRate::new("fast", 0.1, window, window)) }

fn stores<const COUNT: usize>(every: &str, listening: [(&Machine, SocketAddr); COUNT]) -> Collection {
    collection().every(every).stores(listening.map(|(machine, listen)| observation_store(machine, listen.to_string(), format!("http://{listen}"))))
}

fn sampling(project: &Project) -> Sources { Sources::from(Daemons { home: project.folder.path().to_owned(), ..Daemons::default() }) }

fn monitor(project: &Project, on: &str, watched: &Backend, sources: Option<Sources>) -> Outcome<Running> {
    let document = document(watched)?;
    let named = document.environments.first().ok_or("the backend declares an environment")?;
    let engine = Engine::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))?;
    let host = Host::new(project.folder.path().to_owned(), project.home.path().to_owned(), engine);
    let run = Run::new("apply");
    let operator = Context::new(&run, &host, &document).operator(named.id.name())?;
    let placement = solved(&document, named, observed(named))?;
    let monitor = Monitor::new(&operator, &placement, &placement.entrances, &format!("machine:{on}").parse()?, project.path(HISTORY))?.ok_or_else(|| format!("{on} has nothing to watch"))?;
    project.write("monitor.json", &serde_json::to_string(&monitor.sampling(sources)?)?)?;
    project.engine(&["internal", "maintain", "monitor"]).arg(project.path("monitor.json")).start()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[tokio::test]
async fn a_rejected_machine_batch_records_the_failed_attempt_at_its_original_time() -> Outcome {
    let project = Project::declaring(&backend("tools"))?;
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
    let (status, report) = project.engine(&["metrics", "--retain", "--history", HISTORY]).answered::<Value>().await?;
    let (host, machine) = report["machines"].as_object().into_iter().flatten().exactly_one().map_err(|_| "expected a local machine sample")?;
    let origin = ServiceIdentity { host: Some(host.clone()), ..ServiceIdentity::default() };
    let query = Query { origin, ..Query::from(SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() }) };
    let marker = store.read(&query, Timestamp::now()).await?.records.into_iter().exactly_one().map_err(|_| "expected one retained machine attempt")?;
    assert_eq!((status, marker.has("collection.source", "host")), (ExitCode::Unavailable, true), "{marker:?}");
    assert_matches!(marker.samples.as_slice(), [Sample { at, value: Some(0.0), .. }] if json!(at) == machine[0]["observed"], "{marker:?}");
    Ok(())
}

#[rstest]
#[case::too_early(StatusCode::TOO_EARLY, ExitCode::TempFail, DeliveryState::Pending)]
#[case::failed_precondition(StatusCode::PRECONDITION_FAILED, ExitCode::DataErr, DeliveryState::Refused)]
#[tokio::test]
async fn a_webhook_failure_reports_whether_delivery_will_retry(#[case] answer: StatusCode, #[case] exit: ExitCode, #[case] left: DeliveryState) -> Outcome {
    let (project, mut site) = (Project::new(&[])?, Site::down(answer).await?);
    let store = failed_probe(&project, &site).await?;
    let evaluated = evaluation(&project, "pages", &site, Some(FAST)).within(WITHIN).await?;
    let occurrences = alerts(&store).await?;
    let deliveries = occurrences.iter().flat_map(|alert| alert.recipients.values()).map(|recipient| (recipient.firing.id, recipient.firing.state)).collect_vec();
    let sent = site.received().into_iter().map(|sent| (sent.delivery, left)).collect_vec();
    assert_eq!((ExitCode::try_from(evaluated.status)?, sent.len(), &deliveries), (exit, 1, &sent), "{evaluated:?}");
    Ok(())
}

#[tokio::test]
async fn an_objective_without_rules_ends_its_own_alert_and_none_of_another_over_the_same_probe() -> Outcome {
    let (project, mut phone, mut desk) = (Project::new(&[])?, Site::down(StatusCode::OK).await?, Site::down(StatusCode::OK).await?);
    failed_probe(&project, &phone).await?;
    for (objective, receiver, alert) in [("pages", &phone, Some(FAST)), ("tickets", &desk, Some(FAST)), ("tickets", &desk, None)] {
        evaluation(&project, objective, receiver, alert).text().await?;
    }
    let told = [&mut phone, &mut desk].map(|receiver| receiver.received().into_iter().map(|sent| (sent.alert.rule, sent.firing)).collect_vec());
    let fast = |is_firing: bool| ("fast".to_owned(), is_firing);
    assert_eq!(told, [vec![fast(true)], vec![fast(true), fast(false)]]);
    Ok(())
}

// --- [SERVICE]

#[rstest]
#[case::former_container_failed(0.0, 1.0)]
#[case::present_container_failed(1.0, 0.0)]
#[tokio::test]
async fn a_monitor_is_healthy_by_the_latest_sample_of_a_machine(#[case] former: f64, #[case] present: f64) -> Outcome {
    let project = Project::new(&[])?;
    let (telemetry, now) = (TelemetryStore::new(&project.path(HISTORY)), Timestamp::now());
    for (age, container) in [(20, ("former", former)), (10, ("present", present))] {
        let at = now - SignedDuration::from_secs(age);
        telemetry.record(&collected(MACHINE, at, container)?, at, None).await?;
    }
    let mut monitor = monitor(&project, MACHINE, &watched(environment(PROBE.environment).machines(host(MACHINE)).collection(collection())), None)?;
    let health = monitor.until(evaluated(&telemetry, 1)).await??;
    assert_eq!(health.samples.last().and_then(|sample| sample.value), Some(present), "{health:?}");
    Ok(())
}

#[rstest]
#[case::lost(&[], &[("machine-silent", Some("db"))])]
#[case::switched_off(&["db"], &[])]
#[tokio::test]
async fn a_silent_machine_is_an_alert_of_its_own_unless_it_was_switched_off_and_the_monitor_stays_healthy(#[case] off: &[&str], #[case] expected: &[(&str, Option<&str>)]) -> Outcome {
    let (project, now) = (Project::new(&[])?, Timestamp::now());
    let off = off.iter().map(|machine| (machine, now)).collect::<BTreeMap<_, _>>();
    project.write("leader.json", &json!({ "session": null, "former": null, "through": now, "waiting": {}, "reached": [], "off": off }).to_string())?;
    let history = project.path(HISTORY);
    let (telemetry, store, sampled) = (TelemetryStore::new(&history), MonitoringStore::new(&history), now - SignedDuration::from_mins(6));
    telemetry.record(&collected("db", sampled, ("app", 1.0))?, sampled, None).await?;
    let subject = [("host.name", "db"), ("metric", "collection.success")].map(|(label, value)| (label.to_owned(), value.to_owned())).into();
    let seen = json!({ "threshold": { "absent": { "held": Duration::from_mins(5) } }, "latest": [sampled, 1.0] });
    let known = Alert { rule: "sampled".to_owned(), subject, state: AlertState::Clear, severity: Severity::Warning, since: None, evidence: seen };
    let (definition, through) = (format!("{}/{}/monitor/evaluation/metrics", PROBE.namespace, PROBE.environment), now - SignedDuration::from_mins(5));
    store.observe(&Evaluation { definition, through, rules: ["sampled".to_owned()].into(), alerts: vec![known], coverage: Coverage::default() }, &[]).await?;

    let ([db, web], [listen]) = (["db", MACHINE].map(host), unused_addresses()?);
    let production = environment(PROBE.environment).machines([&db, &web]).collection(stores("1s", [(&web, listen)])).alerts(alert("sampled=absent:5m", "collection.success"));
    let mut monitor = monitor(&project, MACHINE, &watched(production), None)?;
    let sampling = async {
        loop {
            let at = Timestamp::now();
            telemetry.record(&collected(MACHINE, at, ("app", 1.0))?, at, None).await?;
            sleep(Duration::from_millis(500)).await;
        }
    };
    let health = tokio::select! {
        ended = sampling => return ended,
        health = monitor.until(evaluated(&telemetry, 9)) => health??,
    };
    let open = alerts(&store).await?;
    let named = open.iter().map(|alert| (alert.alert.rule.as_str(), alert.alert.subject.get("host.name").map(String::as_str))).collect_vec();
    assert_eq!((health.samples.last().and_then(|sample| sample.value), named.as_slice()), (Some(1.0), expected), "{open:?}");
    Ok(())
}

#[tokio::test]
async fn changes_that_no_archive_holds_in_time_are_an_alert_for_their_server_alone() -> Outcome {
    let project = Project::new(&[])?;
    let (history, now) = (project.path(HISTORY), Timestamp::now());
    let telemetry = TelemetryStore::new(&history);
    let aged = |server, seconds| (vec![("host.name", MACHINE), ("service.name", server)], gauge("postgresql.archiver.recovery_point.age", "s", now, seconds));
    telemetry.record(&reported([aged("carts", 200.0), aged("orders", 400.0)])?, now, None).await?;
    telemetry.record(&collected(MACHINE, now, ("app", 1.0))?, now, None).await?;
    let archiving = backups(s3_compatible("archives", "https://objects.test", "here")).continuous(ContinuousArchiving::new("14d").recovery_point_objective("5m"));
    let production = environment(PROBE.environment).machines(host(MACHINE)).collection(collection()).backup(archiving);
    monitor(&project, MACHINE, &watched(production), None)?.until(evaluated(&telemetry, 1)).await??;
    let open = alerts(&MonitoringStore::new(&history)).await?;
    let named = open.iter().map(|open| (open.alert.rule.as_str(), open.alert.subject.get("service.name").map(String::as_str))).collect_vec();
    assert_eq!(named, [("recovery-point-late", Some("orders"))], "{open:?}");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_requests_counts_the_slow_ones_of_each_period() -> Outcome {
    const MINUTE: i64 = 60;
    let (project, mut site, now) = (Project::new(&[])?, Site::down(StatusCode::OK).await?, Timestamp::now());
    let minute = Timestamp::from_second(now.as_second().div_euclid(MINUTE) * MINUTE)?;
    let ended = |ago: i64| minute - SignedDuration::from_secs(ago * MINUTE + MINUTE / 2);
    let points = (1..=10_i64).map(|passed| {
        let slow = 50 * (passed - 5).max(0);
        let counts = [100 * passed - slow, slow, 0].map(|count| count.to_string());
        json!({
            "attributes": [{ "key": "http.response.status_code", "value": { "intValue": "200" } }], "startTimeUnixNano": "1", "timeUnixNano": ended(10 - passed).as_nanosecond().to_string(),
            "count": (100 * passed).to_string(), "bucketCounts": counts, "explicitBounds": [0.3, 1.0]
        })
    });
    let histogram = json!({ "aggregationTemporality": 2, "dataPoints": points.collect::<Value>() });
    let attributes = vec![("host.name", MACHINE), ("service.name", "ingress"), ("server.address", "shop.example.com"), ("http.route", "/"), ("route.target", "app:shop/process:web")];
    let answers = reported([(attributes, json!({ "name": "http.server.request.duration", "unit": "s", "histogram": histogram }))])?;
    TelemetryStore::new(&project.path(HISTORY)).record(&answers, now, None).await?;

    let (web, shop) = (host(MACHINE), app("shop", node("shop")).processes("web", Process::new().port(8080)));
    let answers = objective("answers", requests(shop.select("web")).within("300ms"), 0.9, "10m").alerts(BurnRate::new("slow", 0.1, "2m", "5m"));
    let entered = receiving(&site).machines(&web).zone(external_zone("shop.internal")).ingress(ingress(&web)).routes(route(shop.select("web")).exposure(Exposure::private()));
    let told = monitor(&project, MACHINE, &watched(entered.objectives(answers)).apps(&shop), None)?.until(site.told("slow")).await??;
    assert!(told.firing, "{told:?}");
    let identity = ProbeIdentity { name: "answers", location: MACHINE, ..PROBE };
    let recorded = MonitoringStore::new(&project.path(HISTORY)).results(identity, minute - SignedDuration::from_mins(7)..minute - SignedDuration::from_mins(3)).await?;
    let late = Some(FailureKind::Late);
    assert_eq!(recorded.into_iter().map(|result| (result.requests, result.failed, result.failure)).collect_vec(), [(100, 0, None), (100, 0, None), (100, 50, late), (100, 50, late)]);
    Ok(())
}

#[tokio::test]
async fn a_monitor_on_a_taken_port_sends_an_alert_and_its_retry_receives_once_the_port_is_free_and_ends_when_told_to() -> Outcome {
    let (project, mut site) = (Project::new(&[])?, Site::down(StatusCode::SERVICE_UNAVAILABLE).await?);
    let taken = TcpListener::bind("127.0.0.1:0").await?;
    let listen = taken.local_addr()?;
    let web = host(MACHINE);
    let production = receiving(&site).machines(&web).collection(stores("1h", [(&web, listen)])).objectives(uptime(&site, "1m"));
    let mut monitor = monitor(&project, MACHINE, &watched(production), Some(sampling(&project)))?;
    let (first, retry) = (monitor.until(site.told("fast")).await??, monitor.until(site.told("fast")).await??);
    assert_eq!((first.firing, &retry), (true, &first), "both before the next evaluation");
    drop(taken);
    let received = async {
        while TcpStream::connect(listen).await.is_err() {
            sleep(Duration::from_millis(100)).await;
        }
    };
    monitor.until(received).await?;
    monitor.signal(Signal::TERM)?;
    let ended = monitor.ended(Duration::from_secs(5)).await?;
    assert!(ended.status.success(), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_monitor_that_cannot_keep_its_history_ends_with_the_reason_though_it_could_go_on_judging() -> Outcome {
    let (project, site) = (Project::new(&[])?, Site::down(StatusCode::OK).await?);
    let path = project.path(HISTORY);
    TelemetryStore::new(&path).expire(Timestamp::now()).await?;
    let refusing = "CREATE TRIGGER reject_a_limit BEFORE INSERT ON retention WHEN NEW.subject = 'metrics' BEGIN SELECT RAISE(ABORT, 'storage full'); END";
    sqlx::raw_sql(refusing).execute(Database::new(&path, "").writer().await?).await?;
    let production = receiving(&site).machines(host(MACHINE)).objectives(uptime(&site, "1m"));
    let ended = monitor(&project, MACHINE, &watched(production), Some(sampling(&project)))?.ended(WITHIN).await?;
    assert_eq!((ended.status.success(), str::from_utf8(&ended.stderr)?.contains("storage full")), (false, true), "{ended:?}");
    Ok(())
}

// --- [LOST_MACHINES]

#[tokio::test]
async fn an_alert_of_a_lost_monitor_is_ended_by_the_next_one_and_told_once() -> Outcome {
    let (first, next, mut site) = (Project::new(&[])?, Project::new(&[])?, Site::down(StatusCode::OK).await?);
    let ([east, west], [here, there]) = (["east", "west"].map(host), unused_addresses()?);
    let shared = stores("1h", [(&east, here), (&west, there)]);
    let watched = watched(receiving(&site).machines([&east, &west]).collection(shared).objectives(uptime(&site, "10s")));
    let lost = monitor(&first, "east", &watched, Some(sampling(&first)))?;
    let _next = monitor(&next, "west", &watched, Some(sampling(&next)))?;
    let opened = site.told("fast").await?;
    let known = MonitoringStore::new(&next.path(HISTORY));
    let taught = async {
        let is_told = |alert: &Occurrence| alert.recipients.values().any(|recipient| recipient.firing.state == DeliveryState::Accepted);
        while !alerts(&known).await?.iter().any(is_told) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, StoreError>(())
    };
    timeout(TAKEOVER, taught).await??;

    lost.killed().await?;
    site.recover();
    let ended = site.told("fast").await?;
    assert_eq!((opened.firing, ended.firing, ended.occurrence), (true, false, opened.occurrence), "{opened:?} {ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_store_ends_the_alert_of_a_lost_machine_that_probed_from_outside_and_takes_over_no_probe_tied_to_it() -> Outcome {
    let (store, away, mut site) = (Project::new(&[])?, Project::new(&[])?, Site::down(StatusCode::OK).await?);
    let ([east, outside], [listen]) = (["east", "outside"].map(host), unused_addresses()?);
    let production = receiving(&site).machines([&east, &outside]).collection(stores("1s", [(&east, listen)])).monitoring(monitoring().probe_from(&outside));
    let watched = watched(production.objectives([uptime(&site, "10s"), objective("tied", probe(&site.address, "1s").on(&outside), 0.9, "1m")]));
    let _store = monitor(&store, "east", &watched, Some(sampling(&store)))?;
    let lost = monitor(&away, "outside", &watched, Some(sampling(&away)))?;
    let known = MonitoringStore::new(&store.path(HISTORY));
    let is_probed_here = async |name| {
        let results = known.results(ProbeIdentity { name, location: "east", ..PROBE }, Timestamp::UNIX_EPOCH..Timestamp::MAX).await?;
        Outcome::Ok(results.iter().any(|check| !check.is_imported))
    };

    let opened = site.told("fast").await?;
    assert_eq!([is_probed_here("uptime").await?, is_probed_here("tied").await?], [false; 2], "the store probes beside the machine outside: {opened:?}");
    lost.killed().await?;
    site.recover();
    let ended = site.told("fast").await?;
    assert_eq!((opened.firing, ended.firing, ended.occurrence), (true, false, opened.occurrence), "{opened:?} {ended:?}");
    assert_eq!([is_probed_here("uptime").await?, is_probed_here("tied").await?], [true, false], "what the store probes in place of the lost machine");
    Ok(())
}
