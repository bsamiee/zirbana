use core::error::Error;

use serde_json::json;

use super::up::site;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn logs_of_several_containers_print_a_line_longer_than_dockers_own_limit_whole() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "logs")?;
    let printing = |script: &str| json!({ "entry": ["sh", "-c", format!("{script}; exec httpd -f")] });
    let long = "a".repeat(40_000);
    let processes = json!({ "long": printing(&format!("head -c {} /dev/zero | tr '\\0' a; echo; echo next", long.len())), "short": printing("echo beside") });
    trial.define(&json!({ "apps": [site(&trial, "served")?, { "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "processes": processes }] }))?;
    let up = trial.up().await?;
    let printed = succeeded(trial.engine(&["logs", "app:notes"])?.output().await?)?;
    let mut lines = printed.lines().map(|line| line.split_once(' ').ok_or_else(|| format!("no address before {} bytes", line.len()))).collect::<Result<Vec<_>, _>>()?;
    lines.sort_unstable();
    let (first, second) = ("machine:local/app:notes/process:long", "machine:local/app:notes/process:short");
    assert_eq!(lines, [(first, long.as_str()), (first, "next"), (second, "beside")]);
    up.interrupted().await
}
