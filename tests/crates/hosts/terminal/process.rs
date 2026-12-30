use core::{convert::identity, error::Error, future::pending, iter, net::Ipv4Addr, time::Duration};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::{env, io, os::fd::OwnedFd, process::Stdio, thread};

use rstest::rstest;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::io::Errno;
use rustix::process::{Pid, getpgid, test_kill_process, test_kill_process_group};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex, sink, split};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, ExitStatus, Process, Streams, line, run, with_group};

// --- [MODULES] -------------------------------------------------------------------------

mod foreground;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const DEADLINE: Duration = Duration::from_secs(10);
const GRACE: Duration = Duration::from_millis(200);

pub(super) fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

pub(super) fn caller() -> io::Result<Option<Command>> {
    let current = thread::current();
    let case = current.name().ok_or_else(|| io::Error::other("the test must run on its named thread"))?;
    let launch = || {
        let mut command = Command::new(env::current_exe()?);
        command.args(["--exact", case, "--nocapture"]).env(case, "").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        Ok(command)
    };
    env::var_os(case).is_none().then(launch).transpose()
}

fn held_group() -> io::Result<(TempDir, OwnedFd)> {
    let folder = TempDir::new()?;
    let idle = folder.path().join("idle");
    mkfifoat(CWD, &idle, Mode::RUSR | Mode::WUSR)?;
    let release = open(&idle, OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
    Ok((folder, release))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROCESS_GROUPS]

#[rstest]
#[case::that_ends_when_asked("read -r release <&3 & echo $$; wait", DEADLINE * 2)]
#[case::of_a_deaf_descendant("(trap '' TERM; echo $$; read -r release <&3) & wait", GRACE)]
#[case::that_forks_while_it_is_killed("trap '' TERM; echo $$; while test -p idle; do read -r release <&3 & kill -KILL $!; wait; done", GRACE)]
#[tokio::test]
async fn an_interrupted_group_ends_with_every_process_it_started(#[case] script: &str, #[case] grace: Duration) -> Result<(), Box<dyn Error>> {
    let (folder, _release) = held_group()?;
    let mut command = shell(&format!("exec 3<idle; {script}"));
    command.current_dir(&folder);
    let ((mut stdout, started), mut stderr) = (duplex(64), sink());
    let running = async {
        let leader = BufReader::new(started).lines().next_line().await?.ok_or("missing group leader")?;
        let pid = Pid::from_raw(leader.parse()?).ok_or("invalid group leader")?;
        getpgid(Some(pid)).map_err(Box::<dyn Error>::from)
    };
    let capture = run(command, Streams::Copied { input: None, stdout: &mut stdout, stderr: &mut stderr }, grace, running);
    let group = timeout(DEADLINE, capture).await??.err().ok_or("the interruption is the outcome")??;
    let ending = async {
        loop {
            match test_kill_process_group(group) {
                Ok(()) => sleep(Duration::from_millis(1)).await,
                Err(error) => break error,
            }
        }
    };
    assert_eq!(timeout(DEADLINE, ending).await?, Errno::SRCH, "group {group} after {script}");
    Ok(())
}

#[tokio::test]
async fn a_command_that_ends_by_itself_leaves_its_descendants_running() -> Result<(), Box<dyn Error>> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (folder, _release) = held_group()?;
    let input = b"input\0\n";
    let mut command = shell(r#"exec 3<idle; cat; read -r release <&3 & echo "$!" >&2; exit 7"#);
    command.current_dir(&folder);
    let capture = run(command, Streams::Copied { input: Some(input), stdout: &mut stdout, stderr: &mut stderr }, GRACE, pending::<()>());
    let output = timeout(DEADLINE, capture).await??;
    assert_eq!((output, stdout.as_slice()), (Ok(ExitStatus::Exited(7)), input.as_slice()), "output queued before the command exited, whose pipes a descendant holds");
    let descendant = Pid::from_raw(str::from_utf8(&stderr)?.trim_end().parse()?).ok_or("missing descendant")?;
    assert_eq!(test_kill_process(descendant), Ok(()), "a stop alone ends what a command leaves behind");
    Ok(())
}

// --- [STREAMS]

#[rstest]
#[case::reader_who_asked_for_it(Process::fail_on_exit_status, true)]
#[case::reader_who_did_not(identity, false)]
#[tokio::test]
async fn a_failed_command_ends_its_stream_in_failure_only_for_a(#[case] configure: fn(Process<io::Error>) -> Process<io::Error>, #[case] is_checked: bool) -> Result<(), Box<dyn Error>> {
    const SCRIPT: &str = "cat; echo diagnostic >&2; exit 37";
    let mut process = configure(Process::spawn(&mut shell(SCRIPT))?);
    let input = b"source\0\n";
    process.write_all(input).await?;
    process.shutdown().await?;
    let mut output = Vec::new();
    let ended = process.read_to_end(&mut output).await;
    assert_eq!((output.as_slice(), ended.is_err()), (input.as_slice(), is_checked), "stream from {SCRIPT}");
    let want = CommandError { command: line(["sh", "-c", SCRIPT]), status: ExitStatus::Exited(37), diagnostic: "diagnostic".to_owned() };
    match ended {
        Err(failure) => assert_eq!(failure.downcast::<io::Error>()?.downcast::<CommandError>()?, want, "failure from {SCRIPT}"),
        Ok(_) => assert_eq!(process.output(tokio::io::empty()).await?.status, want.status, "status from {SCRIPT}"),
    }
    Ok(())
}

#[tokio::test]
async fn a_reader_hears_a_program_that_answers_while_another_task_writes_to_it() -> Result<(), Box<dyn Error>> {
    let (started, ready) = oneshot::channel();
    let ((output, mut reply), (answer, answered)) = (duplex(1), oneshot::channel::<u8>());
    let ending = async move {
        started.send(()).map_err(|()| io::ErrorKind::BrokenPipe)?;
        reply.write_u8(answered.await.map_err(io::Error::other)?).await?;
        Ok((ExitStatus::Exited(0), Capture::default()))
    };
    let (mut read, mut write) = split(Process::new("bridge".to_owned(), sink(), output, ending, io::Error::other));
    let reading = tokio::spawn(async move { read.read_u8().await });
    timeout(DEADLINE, ready).await??;
    write.write_all(b"question").await?;
    let response = b'!';
    answer.send(response).map_err(|_| "the reader stopped before the answer")?;
    assert_eq!(timeout(DEADLINE, reading).await???, response, "answer from the read half");
    Ok(())
}

#[tokio::test]
async fn input_that_breaks_off_is_the_failure_of_the_command() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (connected, accepted) = tokio::join!(TcpStream::connect(listener.local_addr()?), listener.accept());
    let (mut peer, (input, _)) = (connected?, accepted?);
    peer.write_all(b"row\n").await?;
    peer.set_zero_linger()?;
    drop(peer);
    let failed = Process::spawn(&mut shell("cat"))?.output(input).await;
    assert_eq!(failed.map_err(|failure| failure.kind()), Err(io::ErrorKind::ConnectionReset), "input ended by TCP reset");
    Ok(())
}

// --- [USER_GROUPS]

#[test]
fn a_command_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let path = "/usr/bin:/bin:/opt/trial tools:/opt/a'path";
    let words = [b"it's".as_slice(), b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${GROUP_COMMAND-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let rerun = with_group("docker", Some(OsStr::new(path)), invocation).map_err(io::Error::other)?;
    let handed = rerun.get_args().last().unwrap_or_default();
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = std::process::Command::new("/bin/sh").arg("-c").arg(handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([path.as_bytes(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
    assert_eq!((rerun.get_program(), printed.stdout), (OsStr::new("sg"), want), "`/bin/sh -c {handed:?}` under a login shell whose start set `PATH=/var/empty`");
    Ok(())
}
