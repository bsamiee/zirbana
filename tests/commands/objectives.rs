use core::{assert_matches, error::Error, num::NonZero};
use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{Receiver, channel};

use axum::{Json, Router, http::StatusCode, routing::post};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde::Deserialize;
use sysexits::ExitCode;
use tokio::{process::Command, task::JoinSet};
use zirbana_faults::wire::served;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::probes::{Check, Failure};
use zirbana_monitoring::storage::Notification;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{Database, Query, Sample};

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
    let status = recorded.failure.as_deref().map(str::parse::<StatusCode>).transpose()?;
    assert_eq!((probed.status, status), (Ok(ExitCode::Unavailable), Some(StatusCode::METHOD_NOT_ALLOWED)), "{probed:?}");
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

async fn evaluate(project: &Project, objective: &str, receiver: &str, rules: &[&str]) -> io::Result<CommandOutput> {
    let stated = ["slo", objective, "--target", "0.9", "--window", "1m", "--webhook", receiver];
    telemetry(project, stated.into_iter().chain(rules.iter().copied())).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rejected_machine_batch_records_the_failed_attempt_at_its_original_time() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Attempt {
        attempted: Timestamp,
    }
    #[derive(Deserialize)]
    struct Report {
        machines: BTreeMap<String, Attempt>,
    }

    let project = Project::declaring("")?;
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
    let (host, attempt) = report.machines.into_iter().exactly_one().map_err(|_| "expected a local machine sample")?;
    let query = Query { host: Some(host), metric: Some("collection.success".to_owned()), ..Query::default() };
    let marker = store.series(&query, Timestamp::now()).await?.records.into_iter().exactly_one().map_err(|_| "expected one retained machine attempt")?;
    let source = marker.resource.get("collection.source").and_then(serde_json::Value::as_str);
    assert_matches!((source, marker.samples.as_slice()), (Some("host"), [Sample { at, value: Some(0.0), .. }]) if *at == attempt.attempted, "{marker:?}");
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
    let answer = evaluate(&project, "pages", &endpoint, &[FAST]).await?;
    let sent = calls.try_iter().exactly_one().map_err(|_| "expected one notification")?;
    let active = store.occurrences(true, None, NonZero::<u32>::MAX).await?;
    let delivery = store.deliveries(&active).await?.into_iter().exactly_one().map_err(|_| "expected one webhook delivery")?;
    assert_eq!((&delivery.delivery, answer.status, delivery.retry_at.is_some(), delivery.refused.is_some()), (&sent.delivery, Ok(exit), retry, !retry), "{answer:?} {delivery:?}");
    Ok(())
}

#[tokio::test]
async fn objectives_of_one_probe_keep_their_alerts_and_receivers_apart() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let ((phone, calls, _ringing), (desk, tickets, _filing)) = (receiving(StatusCode::OK).await?, receiving(StatusCode::OK).await?);
    failed_probe(&project, &phone).await?;

    let accepted = async |objective: &str, receiver: &str, rules: &[&str]| {
        let answer = evaluate(&project, objective, receiver, rules).await?;
        assert_eq!(answer.status, Ok(ExitCode::Ok), "{objective}: {}", answer.stderr);
        Ok::<_, io::Error>(())
    };
    let told = |received: &Receiver<Notification>| received.try_iter().map(|sent| (sent.alert.rule, sent.firing)).collect::<Vec<_>>();
    let alert = |rule: &str, is_firing: bool| (rule.to_owned(), is_firing);
    accepted("pages", &phone, &[FAST]).await?;
    accepted("tickets", &desk, &[FAST, "--alert=slow=0.1:1m:1m"]).await?;
    assert_eq!((told(&calls), told(&tickets)), (vec![alert("fast", true)], vec![alert("fast", true), alert("slow", true)]));

    accepted("tickets", &desk, &[FAST]).await?;
    assert_eq!((told(&calls), told(&tickets)), (Vec::new(), vec![alert("slow", false)]), "a rule that is left out ends for its own objective alone");
    accepted("tickets", &desk, &[]).await?;
    accepted("pages", &phone, &[FAST]).await?;
    assert_eq!((told(&calls), told(&tickets)), (Vec::new(), vec![alert("fast", false)]), "an objective without rules ends its alerts and no other");
    Ok(())
}
