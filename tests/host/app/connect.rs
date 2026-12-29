use core::error::Error;
use core::time::Duration;

use bollard::models::ExecConfig;
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_terminal::process::ExitStatus;

use crate::support::BUSYBOX;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::interrupted(Some(Signal::INT))]
#[case::reader_closed(None)]
#[tokio::test]
async fn a_command_ends_in_its_container_when_its_client_is_interrupted_or_its_reader_leaves(#[case] signal: Option<Signal>) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "connect")?;
    trial.define(&json!({ "local": { "containers": [{ "id": "container:web", "image": BUSYBOX, "command": ["httpd", "-f"] }] } }))?;
    trial.converge().await?;
    let container = trial.running().await?.remove("web").ok_or("the container never started")?;
    let mut client = trial.engine(&["connect", "container:web", "--", "yes"])?.spawn()?;
    let mut printed = client.stdout.take().ok_or("the client has no output")?;
    printed.read_exact(&mut [0; 2]).await?;
    match signal {
        Some(signal) => kill_process(client.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the client has ended")?, signal)?,
        None => drop(printed),
    }
    timeout(Duration::from_mins(1), client.wait()).await??;
    let left = docker.capture(&container, ExecConfig { cmd: Some(["pgrep", "yes"].map(str::to_owned).into()), ..ExecConfig::default() }, None, Limits { .. }).await?;
    assert_eq!((left.status, left.stdout), (ExitStatus::Exited(1), Vec::new()));
    Ok(())
}
