use core::{error::Error, pin::pin, time::Duration};

use futures::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde_json::json;
use tokio::{process::Command, time::timeout};
use zirbana_deployment::host::duty::VARIABLE;
use zirbana_telemetry::storage::{Query, SeriesFilter, StoreError};
use zirbana_telemetry::{Batch, Protocol, Signal, TelemetryStore};

use super::{PROBE, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const MACHINE: &str = "web";

fn collection(at: Timestamp, container: &str, is_sampled: bool) -> Result<Batch, Box<dyn Error>> {
    let reading = |source: &str, id: Option<&str>, value: f64| {
        let resource = [("service.namespace", PROBE.namespace), ("deployment.environment.name", PROBE.environment), ("host.name", MACHINE), ("collection.source", source)];
        let attributes = resource.into_iter().chain(id.map(|id| ("container.id", id))).map(|(key, text)| json!({ "key": key, "value": { "stringValue": text } })).collect::<Vec<_>>();
        let points = [json!({ "timeUnixNano": at.as_nanosecond().to_string(), "asDouble": value })];
        json!({ "resource": { "attributes": attributes }, "scopeMetrics": [{ "metrics": [{ "name": "collection.success", "unit": "1", "gauge": { "dataPoints": points } }] }] })
    };
    let request = json!({ "resourceMetrics": [reading("host", None, 1.0), reading("container-usage", Some(container), f64::from(u8::from(is_sampled)))] });
    Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?).map_err(|error| -> Box<dyn Error> { error })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::former_container_failed(false, true, 1.0)]
#[case::present_container_failed(true, false, 0.0)]
#[tokio::test]
async fn a_monitor_is_healthy_by_the_latest_sample_of_a_machine(#[case] former: bool, #[case] present: bool, #[case] health: f64) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (observations, minute) = (project.path("observations.sqlite3"), Duration::from_mins(1));
    let telemetry = TelemetryStore::new(&observations);
    let now = Timestamp::now();
    for (age, container, is_sampled) in [(20, "former", former), (10, "present", present)] {
        let at = now - SignedDuration::from_secs(age);
        telemetry.record(&collection(at, container, is_sampled)?, at, None, &[]).await?;
    }
    let settings = json!({
        "namespace": PROBE.namespace, "environment": PROBE.environment, "machine": MACHINE, "database": project.path("monitoring.sqlite3"),
        "collection": { "database": observations, "hosts": [MACHINE], "scrapes": [] }, "health": { "database": observations, "forwarding": null, "report": null },
        "period": minute, "retain": minute, "disabled": [], "rules": [], "receivers": [], "routes": [], "objectives": []
    });
    let path = project.path("monitor.json");
    fs_err::write(&path, settings.to_string())?;
    let duty = json!({ "monitor": { "path": path, "revision": "" } });
    let _monitor = Command::from(project.engine(&["internal", "maintain"])).env(VARIABLE, duty.to_string()).kill_on_drop(true).spawn()?;
    let reports = telemetry.follow(Query::from(SeriesFilter { metric: Some("monitoring.success".to_owned()), ..SeriesFilter::default() }));
    let mut workers = pin!(reports.map_ok(|page| stream::iter(page.records).map(Ok::<_, StoreError>)).try_flatten());
    let worker = timeout(Duration::from_secs(20), workers.next()).await?.ok_or("the monitor recorded no health")??;
    assert_eq!(worker.samples.last().and_then(|sample| sample.value), Some(health), "{worker:?}");
    Ok(())
}
