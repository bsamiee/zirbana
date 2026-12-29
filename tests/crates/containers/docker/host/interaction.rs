use std::os::fd::{AsFd, OwnedFd};
use std::{env, io};

use bollard::models::ExecConfig;
use futures::future;
use rstest::rstest;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Signal, getpid, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, duplex};
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, Project};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use super::{ENDING, Outcome, echoing, engine, project, shell, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started() -> Outcome<(Docker, Project, String)> {
    let (docker, project) = (engine()?, project("interaction")?);
    let id = docker.converge(&echoing(&project, "web")).await.map_err(shown)?;
    Ok((docker, project, id))
}

fn terminal() -> io::Result<(OwnedFd, OwnedFd)> {
    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let peer = rustix::fs::open(ptsname(&controller, Vec::new())?, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())?;
    Ok((controller, peer))
}

const fn sized(rows: u16, columns: u16) -> Winsize { Winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_command_learns_the_type_of_its_terminal_and_each_size() -> Outcome<()> {
    let ((docker, project, id), (controller, peer)) = (started().await?, terminal()?);
    tcsetwinsize(&controller, sized(24, 80))?;
    let ((input, _typing), (output, screen)) = (duplex(64), duplex(4096));
    let console = Console::new(input, output, Vec::new(), Terminal::open(peer.as_fd(), peer.as_fd())?);
    let script = "first=$(stty size); echo $first $TERM; until [ \"$(stty size)\" != \"$first\" ]; do sleep 0.1; done; stty size; exit 3";
    let watching = async {
        let mut lines = BufReader::new(screen).lines();
        let first = lines.next_line().await?;
        tcsetwinsize(&controller, sized(30, 100))?;
        kill_process(getpid(), Signal::WINCH)?;
        io::Result::Ok([first, lines.next_line().await?])
    };
    let (ended, seen) = timeout(ENDING, future::join(docker.interact(&project.namespace, &id, shell(script), console), watching)).await?;
    let named = env::var("TERM").ok().filter(|term| !term.is_empty()).unwrap_or_else(|| "xterm".to_owned());
    assert_eq!((ended?, seen?), (ExitStatus::Exited(3), [Some(format!("24 80 {named}")), Some("30 100".to_owned())]));
    Ok(())
}

#[rstest]
#[case::caller_gives_up(None)]
#[case::reader_leaves(Some(ExitStatus::Exited(129)))]
#[tokio::test]
async fn a_command_ends_in_its_container_with_its_caller_or_its_reader(#[case] expected: Option<ExitStatus>) -> Outcome<()> {
    let (docker, project, id) = started().await?;
    let ((input, _typing), (output, mut reader)) = (duplex(64), duplex(64));
    let mut printed = [0; 2];
    let mut interacting = Box::pin(docker.interact(&project.namespace, &id, shell("exec yes"), Console::new(input, output, Vec::new(), None)));
    tokio::select! {
        ended = &mut interacting => return Err(format!("{ended:?} while its output was read").into()),
        read = reader.read_exact(&mut printed) => { read?; }
    }
    let ended = match expected {
        None => {
            drop(interacting);
            None
        }
        Some(_) => {
            drop(reader);
            Some(timeout(ENDING, interacting).await??)
        }
    };
    timeout(ENDING, docker.finished()).await?;
    let left = docker.capture(&id, ExecConfig { cmd: Some(["pgrep", "yes"].map(str::to_owned).into()), ..ExecConfig::default() }, None, Limits { .. }).await?;
    assert_eq!((ended, left.status, left.stdout), (expected, ExitStatus::Exited(1), Vec::new()));
    Ok(())
}
