use core::error::Error;

use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_deployment::observation::retention;
use zirbana_metrics::history::History;
use zirbana_metrics::otlp::Batch;

use super::{Process, engine};

#[tokio::test]
async fn an_objective_distinguishes_missing_probes_from_a_recorded_outage() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let through = "2001-03-27T19:52:00Z";
    let path = home.path().join("history.sqlite");
    let objective = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let output = Process::captured(
            engine(home.path())
                .args(["observe", "objective", "--name", "health", "--vantage", "external", "--namespace", "shop", "--environment", "production", "--until", through, "--json", "--history"])
                .arg(&path)
                .args(args),
        )?;
        assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "{args:?}");
        let mut report: serde_json::Map<String, Value> = zirbana_document::wire::read(&output.stdout)?;
        let evaluated: Timestamp = serde_path_to_error::deserialize(report.remove("evaluated_at").ok_or("the report omitted its evaluation time")?)?;
        assert!(evaluated >= through.parse()?, "a historical objective was evaluated at {evaluated}");
        Ok(Value::Object(report))
    };
    let probe = json!({ "name": "health", "vantage": "external", "namespace": "shop", "environment": "production" });
    assert_eq!(
        objective(&["--target", "0.999"])?,
        json!({
            "probe": probe,
            "through": through,
            "target": 0.999,
            "window": { "secs": 7 * 24 * 60 * 60, "nanos": 0 },
            "every": { "secs": 60, "nanos": 0 },
            "measured": { "expected": 7 * 24 * 60, "available": 0, "failed": 0 },
            "availability": null,
            "met": null,
            "spent": 0.0,
            "outages": [],
            "alerts": []
        }),
        "a week of minute slots remains unknown without measurements"
    );

    let attribute = |key: &str, value: &str| KeyValue { key: key.to_owned(), value: Some(AnyValue { value: Some(StringValue(value.to_owned())) }), ..KeyValue::default() };
    let (began, recovered) = ("2001-03-27T19:49:00Z", "2001-03-27T19:50:00Z");
    let readings = [(began, "external", Some("503")), (recovered, "external", None), ("2001-03-27T19:51:00Z", "internal", Some("timeout"))]
        .into_iter()
        .map(|(at, vantage, cause)| {
            Ok::<_, Box<dyn Error>>(LogRecord {
                time_unix_nano: u64::try_from(at.parse::<Timestamp>()?.as_nanosecond())?,
                event_name: "probe.http".to_owned(),
                attributes: core::iter::once(attribute("probe.vantage", vantage)).chain(cause.map(|cause| attribute("error.type", cause))).collect(),
                ..LogRecord::default()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let sample = Batch::Logs(ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: [("service.namespace", "shop"), ("service.name", "health"), ("deployment.environment.name", "production")].map(|(key, value)| attribute(key, value)).into(),
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs { log_records: readings, ..ScopeLogs::default() }],
            ..ResourceLogs::default()
        }],
    });
    let retained = History::open(&path, retention()).await?.record(&sample, Timestamp::now(), None).await?;
    assert!(retained.sequence.is_some(), "recorded probe samples must reach the history");

    let uncertain = objective(&["--target", "0.75", "--window", "4m"])?;
    assert_eq!(
        uncertain,
        json!({
            "probe": probe,
            "through": through,
            "target": 0.75,
            "window": { "secs": 4 * 60, "nanos": 0 },
            "every": { "secs": 60, "nanos": 0 },
            "measured": { "expected": 4, "available": 1, "failed": 1 },
            "availability": 0.5,
            "met": null,
            "spent": 1.0,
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
