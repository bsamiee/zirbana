use core::error::Error;
use core::time::Duration;

use bollard::models::ExecConfig;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_terminal::process::ExitStatus;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_command_ends_in_its_container_when_its_client_is_interrupted_or_its_reader_leaves() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "connect")?;
    trial.define(&json!({ "local": { "containers": [{ "id": "container:web", "image": BUSYBOX, "command": ["sleep", "600"] }] } }))?;
    succeeded(trial.engine(&["apply"])?.output().await?)?;
    let container = trial.running().await?.into_values().next().ok_or("the container runs")?;
    for is_interrupted in [true, false] {
        let mut client = trial.engine(&["connect", "container:web", "--", "yes"])?.spawn()?;
        let mut printed = client.stdout.take().ok_or("the client has an output")?;
        printed.read_exact(&mut [0; 2]).await?;
        let _unread = if is_interrupted {
            kill_process(client.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the client has ended")?, Signal::INT)?;
            Some(printed)
        } else {
            drop(printed);
            None
        };
        timeout(Duration::from_mins(1), client.wait()).await??;
        let left = docker.capture(&container, ExecConfig { cmd: Some(["pgrep", "yes"].map(str::to_owned).into()), ..ExecConfig::default() }, None, Limits { .. }).await?;
        assert_eq!((left.status, String::from_utf8(left.stdout)?), (ExitStatus::Exited(1), String::new()), "interrupted: {is_interrupted}");
    }
    Ok(())
}
