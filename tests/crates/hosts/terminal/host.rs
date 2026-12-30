use core::{error::Error, time::Duration};

use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use tokio::io::{AsyncBufReadExt, BufReader, duplex, sink};
use tokio::time::timeout;
use zirbana_terminal::process::{Streams, run};

use super::process::{DEADLINE, shell};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_stop_reaches_the_processes_a_command_started_as_another_user() -> Result<(), Box<dyn Error>> {
    let command = shell(r#"sudo -n sh -c 'echo $$; exec sleep "$0"' 600 & wait"#);
    let ((mut stdout, started), mut stderr) = (duplex(64), sink());
    let running = async {
        let line = BufReader::new(started).lines().next_line().await?.ok_or("sudo starts nothing here")?;
        Ok::<_, Box<dyn Error>>(Pid::from_raw(line.parse()?).ok_or("invalid process")?)
    };
    let stopping = run(command, Streams::Copied { input: None, stdout: &mut stdout, stderr: &mut stderr }, Duration::from_mins(5), running);
    let process = timeout(DEADLINE, stopping).await??.err().ok_or("the command ended by itself")??;
    assert_eq!(test_kill_process(process), Err(Errno::SRCH), "a process of root after its command was stopped");
    Ok(())
}
