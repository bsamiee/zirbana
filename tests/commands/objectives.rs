use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use axum::{Json, Router, http::StatusCode, routing::post};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::sync::mpsc::unbounded_channel;
use tokio::{process::Command, task::JoinSet, time::timeout};
use zirbana_deployment::host::duty::VARIABLE;
use zirbana_faults::wire::served;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::probes::{Check, Failure, FailureKind};
use zirbana_monitoring::storage::{DeliveryState, Notification};
use zirbana_telemetry::storage::{Database, Query, Sample, SeriesFilter};
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

use super::{CommandOutput, PROBE, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const HISTORY: &str = "observations.sqlite3";
const FAST: &str = "--alert=fast=0.1:1m:1m";

async fn telemetry<'argument>(project: &Project, arguments: impl IntoIterator<Item = &'argument str>) -> io::Result<CommandOutput> {
    Command::from(project.probing(arguments)).args(["--every", "1s", "--history", HISTORY]).kill_on_drop(true).output().await.map(CommandOutput::from)
}

async fn failed_probe(project: &Project, endpoint: &str) -> Result<MonitoringStore, Box<dyn Error>> {
    let probed = telemetry(project, ["probe", endpoint]).await?;
    let store = MonitoringStore::new(&project.path(HISTORY));
    let recorded = store.results(PROBE, Timestamp::UNIX_EPOCH..Timestamp::MAX).await?.into_iter().exactly_one().map_err(|_| "expected one probe result")?;
    assert_eq!((probed.status, recorded.failure), (Ok(ExitCode::Unavailable), Some(FailureKind::Status(StatusCode::METHOD_NOT_ALLOWED))), "{probed:?}");
    let failure = recorded.failure.map(|kind| Failure { kind, message: String::new() });
    let started = recorded.started - SignedDuration::from_secs(1);
    store.record_check(&Check { probe: PROBE, endpoint: endpoint.to_owned(), started, failure, .. }).await?;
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

// --- [TESTS] ---------------------------------------------------------------------------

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
    let delivery = store.history(false, None, NonZero::<u32>::MAX, Timestamp::now()).await?.deliveries.into_iter().exactly_one().map_err(|_| "expected one webhook delivery")?;
    let will_retry = matches!(delivery.state, DeliveryState::Pending { .. });
    assert_eq!((&delivery.delivery, answer.status, will_retry), (&sent.delivery, Ok(exit), retry), "{answer:?} {delivery:?}");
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
    let (endpoint, hour) = (format!("{endpoint}/alerts"), Duration::from_hours(1));
    let settings = json!({
        "namespace": PROBE.namespace, "environment": PROBE.environment, "machine": "web", "database": project.path("monitoring.sqlite3"),
        "collection": null, "period": hour, "retain": hour, "disabled": [], "rules": [], "routes": [], "health": null,
        "receivers": [{ "name": "ops", "minimum": "info", "transport": { "Webhook": { "endpoint": endpoint, "headers": {} } }, "timeout": Duration::from_secs(5) }],
        "objectives": [{
            "name": "uptime", "endpoint": endpoint, "target": 0.9, "window": "1m", "every": "1s",
            "alerts": [{ "name": "fast", "budget": 0.1, "short": "1m", "long": "1m" }]
        }]
    });
    let path = project.path("monitor.json");
    fs_err::write(&path, settings.to_string())?;
    let duty = json!({ "monitor": { "path": path, "revision": "" } });
    let _monitor = Command::from(project.engine(&["internal", "maintain"])).env(VARIABLE, duty.to_string()).kill_on_drop(true).spawn()?;
    let mut next = async || Ok::<_, Box<dyn Error>>(timeout(Duration::from_secs(20), notifications.recv()).await?.ok_or("the receiver ended")?);
    let (first, retry) = (next().await?, next().await?);
    assert_eq!((first.alert.rule.as_str(), first.firing, &retry), ("fast", true, &first));
    Ok(())
}
