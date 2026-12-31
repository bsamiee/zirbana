use core::{error::Error, future::pending, iter, num::NonZero, time::Duration};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::{env, io, process::Stdio, sync::Arc, thread};

use futures::{FutureExt, stream};
use proptest::{collection::vec, prop_assert, prop_assert_eq, property_test};
use tokio::io::{AsyncReadExt, AsyncWriteExt, empty, sink, split};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::yield_now;
use tokio::time::timeout;
use tokio_util::io::{StreamReader, simplex};
use zirbana_terminal::capture::{Capture, Contents};
use zirbana_terminal::process::{CommandError, ExitStatus, Process, line, with_group};

// --- [MODULES] -------------------------------------------------------------------------

mod descendants;
mod foreground;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const DEADLINE: Duration = Duration::from_secs(10);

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

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STREAMS]

#[tokio::test]
async fn a_dropped_process_has_ended_its_work_once_the_drop_returns() {
    let (work, (_, stdout)) = (Arc::new(()), simplex::new(1));
    let held = work.clone();
    let ended = pending().inspect(move |_| drop(held));
    let process = Process::<io::Error>::new("held".to_owned(), sink(), stdout, ended, io::Error::other);
    yield_now().await;
    drop(process);
    assert_eq!(Arc::strong_count(&work), 1, "an owner that waits for the cleanup of its commands finds none begun");
}

#[tokio::test]
async fn a_failed_command_is_a_failure_at_the_end_of_its_stream_and_a_status_beside_its_output() -> Result<(), Box<dyn Error>> {
    const SCRIPT: &str = "cat; echo diagnostic >&2; exit 37";
    let input = b"source\0\n";
    let start = async || {
        let mut process = Process::<io::Error>::spawn(shell(SCRIPT))?;
        process.write_all(input).await?;
        process.shutdown().await?;
        Ok::<_, io::Error>(process)
    };
    let (mut checked, mut unchecked) = (start().await?, start().await?);
    let (mut read, mut output) = (Vec::new(), Vec::new());
    let failure = checked.read_to_end(&mut read).await.err().ok_or("the stream of a failed command counts as whole")?;
    let want = CommandError { command: line(["sh", "-c", SCRIPT]), status: ExitStatus::Exited(37), diagnostic: "diagnostic".to_owned() };
    assert_eq!(failure.downcast::<CommandError>()?, want);
    unchecked.stdout.read_to_end(&mut output).await?;
    assert_eq!(unchecked.output(empty()).await?.status, want.status);
    assert_eq!([read, output], [input; 2]);
    let absent = Process::<io::Error>::spawn(shell("exit 127"))?.read_to_end(&mut Vec::new()).await;
    assert_eq!(absent.map_err(|failure| failure.kind()), Err(io::ErrorKind::NotFound), "a program that its shell cannot find");
    Ok(())
}

#[tokio::test]
async fn a_reader_hears_a_program_that_answers_while_another_task_writes_to_it() -> Result<(), Box<dyn Error>> {
    let (started, ready) = oneshot::channel();
    let ((mut reply, output), (answer, answered)) = (simplex::new(1), oneshot::channel::<u8>());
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
async fn input_that_breaks_off_is_the_failure_of_the_command() -> io::Result<()> {
    let input = StreamReader::new(stream::iter([Ok(b"row\n".as_slice()), Err(io::ErrorKind::ConnectionReset)]));
    let failed = Process::<io::Error>::spawn(shell("cat"))?.output(input).await;
    assert_eq!(failed.map_err(|failure| failure.kind()), Err(io::ErrorKind::ConnectionReset));
    Ok(())
}

// --- [CAPTURES]

#[property_test]
fn a_capture_holds_all_output_or_both_ends_of_it_as_text(
    #[strategy = 1_usize..7] limit: usize, #[strategy = "[aé€🦀]{0,12}"] text: String, #[strategy = vec(1_usize..9, 0..24)] writes: Vec<usize>
) {
    const LONGEST: usize = '🦀'.len_utf8();
    let mut capture = Capture::new(NonZero::try_from(limit)?);
    let rest = writes.into_iter().fold(text.as_bytes(), |rest, length| {
        let (write, rest) = rest.split_at(length.min(rest.len()));
        capture.push(write);
        rest
    });
    capture.push(rest);
    match capture.finish() {
        Contents::Whole(bytes) => prop_assert_eq!((bytes.as_slice(), text.len() <= 2 * limit), (text.as_bytes(), true)),
        Contents::Ends { first, last, omitted } => {
            prop_assert!(text.starts_with(&first) && text.ends_with(&last), "{:?} and {:?}", first, last);
            prop_assert_eq!(first.len() + omitted + last.len(), text.len());
            prop_assert!(omitted > 0 && first.len() + LONGEST > limit && last.len() + LONGEST > limit, "{:?} and {:?} are shorter than whole characters demand", first, last);
        }
    }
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
