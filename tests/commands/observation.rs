use core::error::Error;
use core::time::Duration;

use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::probes::{Answer, Check, Failure, ProbeIdentity};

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
        Ok(zirbana::decoding::read(&output.stdout)?)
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
    let store = MonitoringStore::open(&path).await?;
    for (at, location, failure) in [(began, "external", Some("503")), (recovered, "external", None), ("2001-03-27T19:51:00Z", "internal", Some("timeout"))] {
        let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "health", location };
        let failure = failure.map(|kind| Failure { kind: kind.to_owned(), message: String::new() });
        store
            .record_check(&Check {
                probe: identity,
                endpoint: "https://shop.example/health".to_owned(),
                started: at.parse()?,
                elapsed: Duration::from_millis(8),
                answer: Answer { failure, ..Answer::default() },
            })
            .await?;
    }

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
