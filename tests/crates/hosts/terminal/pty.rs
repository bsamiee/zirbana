use core::{error::Error, time::Duration};

use tokio::time::timeout;
use zirbana_terminal::pty::Pty;

use super::process::shell;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pseudoterminal_returns_what_was_queued_when_its_command_exits() -> Result<(), Box<dyn Error>> {
    let (pty, peer) = Pty::open()?;
    let mut child = shell("test -t 1 && seq 1 2000").stdout(peer).kill_on_drop(true).spawn()?;
    let mut output = Vec::new();
    let exited = async { drop(child.wait().await) };
    timeout(Duration::from_secs(10), pty.relay(&mut output, exited)).await??;
    assert_eq!(str::from_utf8(&output)?.lines().map(str::parse).collect::<Result<Vec<u32>, _>>()?, (1..=2000).collect::<Vec<_>>());
    Ok(())
}
