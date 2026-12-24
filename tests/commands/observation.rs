use core::error::Error;

use jiff::Timestamp;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_telemetry::signals::{Encoding, unix_nanos};
use zirbana_telemetry::storage::Retention;
use zirbana_telemetry::{Batch, Signal, TelemetryStore};

use super::{Process, engine};

#[tokio::test]
async fn an_objective_distinguishes_missing_probes_from_a_recorded_outage() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let through = "2001-03-27T19:52:00Z";
    let path = home.path().join("history.sqlite");
    let objective = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let output = Process::captured(
            engine(home.path())
                .args(["telemetry", "slo", "--name", "health", "--location", "external", "--namespace", "shop", "--environment", "production", "--until", through, "--json", "--history"])
                .arg(&path)
                .args(args),
        )?;
        assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "{args:?}");
        let mut report: serde_json::Map<String, Value> = zirbana::decoding::read(&output.stdout)?;
        let evaluated: Timestamp = serde_path_to_error::deserialize(report.remove("evaluated_at").ok_or("the report omitted its evaluation time")?)?;
        assert!(evaluated >= through.parse()?, "a historical objective was evaluated at {evaluated}");
        Ok(Value::Object(report))
    };
    let probe = json!({ "name": "health", "location": "external", "namespace": "shop", "environment": "production" });
    assert_eq!(
        objective(&["--target", "0.999"])?,
        json!({
            "probe": probe,
            "through": through,
            "target": 0.999,
            "window": { "secs": 7 * 24 * 60 * 60, "nanos": 0 },
            "interval": { "secs": 60, "nanos": 0 },
            "measured": { "expected": 7 * 24 * 60, "available": 0, "failed": 0 },
            "availability": null,
            "met": null,
            "budget_consumed": 0.0,
            "outages": [],
            "alerts": []
        }),
        "a week of minute slots remains unknown without measurements"
    );

    let (began, recovered) = ("2001-03-27T19:49:00Z", "2001-03-27T19:50:00Z");
    let attribute = |key: &str, value: &str| json!({"key": key, "value": {"stringValue": value}});
    let logs = [(began, "external", Some("503")), (recovered, "external", None), ("2001-03-27T19:51:00Z", "internal", Some("timeout"))]
        .into_iter()
        .map(|(at, location, failure)| {
            let attributes = core::iter::once(attribute("probe.location", location)).chain(failure.map(|cause| attribute("error.type", cause))).collect::<Vec<_>>();
            Ok::<_, jiff::Error>(json!({"timeUnixNano": unix_nanos(at.parse()?).to_string(), "eventName": "probe.http", "attributes": attributes}))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let identity = [attribute("service.namespace", "shop"), attribute("service.name", "health"), attribute("deployment.environment.name", "production")];
    let request = json!({"resourceLogs": [{"resource": {"attributes": identity}, "scopeLogs": [{"logRecords": logs}]}]});
    let batch = Batch::decode(Signal::Logs, Encoding::Json, &serde_json::to_vec(&request)?).map_err(std::io::Error::other)?;
    TelemetryStore::open(&path, Retention::default()).await?.record(&batch, Timestamp::now(), None).await?;

    let uncertain = objective(&["--target", "0.75", "--window", "4m"])?;
    assert_eq!(
        uncertain,
        json!({
            "probe": probe,
            "through": through,
            "target": 0.75,
            "window": { "secs": 4 * 60, "nanos": 0 },
            "interval": { "secs": 60, "nanos": 0 },
            "measured": { "expected": 4, "available": 1, "failed": 1 },
            "availability": 0.5,
            "met": null,
            "budget_consumed": 1.0,
            "outages": [{
                "began": began,
                "recovered": recovered,
                "measured": { "expected": 1, "available": 0, "failed": 1 },
                "causes": ["503"]
            }],
            "alerts": []
        }),
        "the observed outage is recorded, but missing slots could still bring availability to 75%"
    );
    assert_eq!(objective(&["--target", "0.76", "--window", "4m"])?.get("met"), Some(&json!(false)), "one failed slot makes any target above 75% impossible");
    Ok(())
}
