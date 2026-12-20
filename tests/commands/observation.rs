use std::error::Error;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Process, engine};

#[test]
fn a_week_without_observations_reports_the_missing_minutes_and_no_verdict() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let output = Process::captured(
        engine(home.path())
            .args(["observe", "objective", "--name", "health", "--vantage", "external", "--namespace", "shop", "--environment", "production"])
            .args(["--target", "0.999", "--json", "--history"])
            .arg(home.path().join("history.sqlite")),
    )?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["measured"], json!({"expected": 7 * 24 * 60, "available": 0, "failed": 0}));
    assert_eq!((report.get("availability"), report.get("met")), (Some(&Value::Null), Some(&Value::Null)));
    Ok(())
}
