use core::assert_matches;
use std::env;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use futures::future;
use rstest::rstest;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Signal, getpid, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, duplex};
use tokio::time::timeout;
use zirbana_docker::DockerError;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus};
use zirbana_terminal::raw_mode::Terminal;

use super::{ENDING, Outcome, Shop, shell};

// --- [FIXTURES] ------------------------------------------------------------------------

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
async fn a_command_keeps_its_status_and_both_streams_and_joins_another_by_a_pipe() -> Outcome<()> {
    let (shop, id) = Shop::serving("commands").await?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let ran = async |script| timeout(ENDING, shop.commands(&id).with_input(&input).run(shell(script))).await;
    let ended = |status, stdout: &str, stderr: &str| CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.into(), stderr: stderr.into() };
    let digest = "1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n";
    assert_eq!(ran("sha256sum; echo done >&2").await??, ended(0, digest, "done\n"));
    assert_eq!(ran("echo refused >&2; exit 9").await??, ended(9, "", "refused\n"), "a command that reads none of its input");
    let CommandOutput { stdout, stderr, .. } = ran("cat >/tmp/record && cat /tmp/record && cat /tmp/record >&2").await??;
    assert!([&stdout, &stderr] == [&input; 2], "{} and {} of {} bytes", stdout.len(), stderr.len(), input.len());
    let piped = async |sent| {
        let sent = shop.commands(&id).open(shell(sent)).await?;
        shop.commands(&id).open(["sha256sum"]).await?.success(sent).await
    };
    assert_eq!(timeout(ENDING, piped("cat /tmp/record")).await??, digest.as_bytes());
    assert_matches!(timeout(ENDING, piped("cat /tmp/record; exit 7")).await?, Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(7), .. }, .. }), "a pipe whose sender fails");
    Ok(())
}

#[tokio::test]
async fn a_command_learns_the_type_of_its_terminal_and_each_size() -> Outcome<()> {
    let ((shop, id), (controller, peer)) = (Shop::serving("commands").await?, terminal()?);
    tcsetwinsize(&controller, sized(24, 80))?;
    let ((input, _typing), (output, screen)) = (duplex(64), duplex(4096));
    let console = Console { terminal: Terminal::open(peer.as_fd(), peer.as_fd())?, ..Console::new(output, Vec::new()).with_input(input) };
    let script = "first=$(stty size); echo $first $TERM; until [ \"$(stty size)\" != \"$first\" ]; do sleep 0.1; done; stty size; exit 3";
    let watching = async {
        let mut lines = BufReader::new(screen).lines();
        let first = lines.next_line().await?;
        tcsetwinsize(&controller, sized(30, 100))?;
        kill_process(getpid(), Signal::WINCH)?;
        io::Result::Ok([first, lines.next_line().await?])
    };
    let (ended, seen) = timeout(ENDING, future::join(shop.commands(&id).interact(shell(script), console), watching)).await?;
    let named = env::var("TERM").ok().filter(|term| !term.is_empty()).unwrap_or_else(|| "xterm".to_owned());
    assert_eq!((ended?, seen?), (ExitStatus::Exited(3), [Some(format!("24 80 {named}")), Some("30 100".to_owned())]));
    Ok(())
}

#[rstest]
#[case::caller_gives_up(None)]
#[case::reader_leaves(Some(ExitStatus::Exited(129)))]
#[tokio::test]
async fn a_command_ends_in_its_container_with_its_caller_or_its_reader(#[case] expected: Option<ExitStatus>) -> Outcome<()> {
    let (shop, id) = Shop::serving("commands").await?;
    let ((input, _typing), (output, mut reader)) = (duplex(64), duplex(64));
    let mut printed = [0; 2];
    let mut interacting = Box::pin(shop.commands(&id).interact(shell("exec yes"), Console::new(output, Vec::new()).with_input(input)));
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
    timeout(ENDING, shop.finished()).await?;
    let left = shop.commands(&id).run(["pgrep", "yes"]).await?;
    assert_eq!((ended, left.status, left.stdout), (expected, ExitStatus::Exited(1), Vec::new()));
    Ok(())
}
