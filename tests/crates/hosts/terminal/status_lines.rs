use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc;
use std::{fs::File, process::Stdio, thread};

use futures::FutureExt;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout};
use vt100::{Color, Parser};
use zirbana_terminal::standard_streams::Reader;
use zirbana_terminal::status_lines::{Amount, LineWriter, Status, StatusLines, Unit};

use super::process::{DEADLINE, caller};
use super::pty;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Emulator {
    controller: OwnedFd,
    output: Reader,
    terminal: Parser,
}

impl Emulator {
    fn open(rows: u16, columns: u16) -> Result<(Self, OwnedFd), Box<dyn Error>> {
        let (controller, peer) = pty::open()?;
        let output = Reader::from_fd(controller.as_fd())?;
        let mut emulator = Self { controller, output, terminal: Parser::default() };
        emulator.resize(rows, columns)?;
        Ok((emulator, peer))
    }

    fn resize(&mut self, rows: u16, columns: u16) -> Result<(), Box<dyn Error>> {
        self.terminal.set_size(NonZero::try_from(rows)?, NonZero::try_from(columns)?);
        Ok(pty::resize(&self.controller, rows, columns)?)
    }

    async fn wait_until(&mut self, is_shown: impl Fn(&str) -> bool) -> Result<String, Box<dyn Error>> {
        let Self { output, terminal, .. } = self;
        let reading = async {
            let mut bytes = Vec::with_capacity(1 << 14);
            while !is_shown(&terminal.screen().contents()) {
                output.read_buf(&mut bytes).await?;
                terminal.process(&bytes);
                bytes.clear();
            }
            Ok::<_, io::Error>(())
        };
        let outcome = timeout(DEADLINE, reading).await;
        let contents = self.terminal.screen().contents();
        outcome.map_err(|_| format!("the screen shows {contents:?}"))??;
        Ok(contents)
    }

    async fn shows(&mut self, rows: &[&str]) -> Result<(), Box<dyn Error>> {
        let expected = rows.join("\n");
        self.wait_until(|contents| contents == expected).await.map(drop).map_err(|failure| format!("expected {expected:?}, {failure}").into())
    }
}

fn status(subject: &'static str, step: &'static str, amount: Option<Amount>) -> Status<&'static str, &'static str> {
    Status { subject, step, amount, since: Timestamp::now() + SignedDuration::from_hours(1) }
}

async fn on_a_terminal<T>(case: impl Future<Output = T>) -> T { on_a("xterm-256color", None, case).await }

async fn on_a<T>(terminal: &str, no_color: Option<&str>, case: impl Future<Output = T>) -> T { temp_env::async_with_vars([("TERM", Some(terminal)), ("NO_COLOR", no_color)], case).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn status_lines_stay_below_what_several_writers_print() -> Result<(), Box<dyn Error>> {
    on_a_terminal(async {
        let (mut screen, peer) = Emulator::open(8, 40)?;
        let lines = StatusLines::open(peer.as_fd())?;
        let (mut api, mut worker) = (lines.writer(peer.as_fd(), "api    | ")?, lines.writer(peer.as_fd(), "worker | ")?);
        lines.show([status("api", "builds", Some(Amount { done: 3, total: Some(10), unit: Unit::Items })), status("worker", "waits for api", None)]);
        screen.shows(&["api     builds  3/10  0s", "worker  waits for api  0s"]).await?;

        write!(api, "listens at ")?;
        writeln!(worker, "ready")?;
        writeln!(api, ":80")?;
        screen.shows(&["worker | ready", "api    | listens at :80", "api     builds  3/10  0s", "worker  waits for api  0s"]).await?;

        screen.resize(8, 22)?;
        screen.shows(&["worker | ready", "api    | listens at :8", "api     bui…  3/10  0s", "worker  waits for…  0s"]).await?;

        let paused = lines.pause()?;
        writeln!(worker, "held back")?;
        File::from(peer.try_clone()?).write_all(b"Password:\n")?;
        screen.shows(&["worker | ready", "api    | listens at :8", "Password:"]).await?;
        drop(paused);
        screen.shows(&["worker | ready", "api    | listens at :8", "Password:", "worker | held back", "api     bui…  3/10  0s", "worker  waits for…  0s"]).await?;

        drop(lines);
        writeln!(worker, "ends")?;
        screen.shows(&["worker | ready", "api    | listens at :8", "Password:", "worker | held back", "worker | ends"]).await
    })
    .await
}

#[tokio::test]
async fn a_program_keeps_its_colors_and_cannot_reach_the_status_lines() -> Result<(), Box<dyn Error>> {
    on_a_terminal(async {
        let (mut screen, peer) = Emulator::open(8, 40)?;
        let lines = StatusLines::open(peer.as_fd())?;
        lines.show([status("api", "builds", None)]);
        screen.shows(&["api  builds  0s"]).await?;
        Write::write_all(&mut lines.writer(peer.as_fd(), "")?, "10%\r100%\r\n\x1b[31mred\nstill\x1b[m plain\x1b[2A\x1b[2K 日本\n\x1b[?1049h\x1b]0;title\x07end".as_bytes())?;
        screen.shows(&["100%", "red", "still plain 日本", "end", "api  builds  0s"]).await?;
        let color = |row, column| screen.terminal.screen().cell(row, column).map(vt100::Cell::fgcolor);
        assert_eq!([color(1, 0), color(2, 0), color(2, 6), color(4, 0)], [Color::Idx(1), Color::Idx(1), Color::Default, Color::Default].map(Some), "red text, its next line, the rest and the status");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_short_terminal_counts_the_status_lines_it_has_no_room_for() -> Result<(), Box<dyn Error>> {
    on_a_terminal(async {
        let (mut screen, peer) = Emulator::open(4, 40)?;
        let lines = StatusLines::open(peer.as_fd())?;
        lines.show(["a", "b", "c", "d", "e"].map(|subject| status(subject, "starts", None)));
        screen.shows(&["a  starts  0s", "b  starts  0s", "… 3 more"]).await?;
        lines.show([Status { since: Timestamp::now() - SignedDuration::from_hours(2), ..status("e", "starts", None) }]);
        screen.wait_until(|contents| contents.starts_with("e  starts  2h")).await?;
        lines.show([] as [Status<&str, &str>; 0]);
        screen.shows(&[]).await
    })
    .await
}

#[rstest]
#[case::without_color("xterm-256color", Some("1"), &["red", "api  builds  0s"])]
#[case::without_capabilities("dumb", None, &["red"])]
#[tokio::test]
async fn a_program_prints_plain_text_on_a_terminal(#[case] terminal: &str, #[case] no_color: Option<&str>, #[case] rows: &[&str]) -> Result<(), Box<dyn Error>> {
    on_a(terminal, no_color, async {
        let (mut screen, peer) = Emulator::open(8, 40)?;
        let lines = StatusLines::open(peer.as_fd())?;
        lines.show([status("api", "builds", None)]);
        writeln!(lines.writer(peer.as_fd(), "")?, "\x1b[31mred")?;
        screen.shows(rows).await?;
        assert_eq!(screen.terminal.screen().cell(0, 0).map(vt100::Cell::fgcolor), Some(Color::Default), "{terminal} with NO_COLOR={no_color:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_terminal_that_stands_still_stops_no_program() -> Result<(), Box<dyn Error>> {
    on_a_terminal(async {
        let (mut screen, peer) = Emulator::open(4, 40)?;
        let lines = StatusLines::open(peer.as_fd())?;
        let mut program = lines.writer(peer.as_fd(), "")?;
        timeout(DEADLINE, AsyncWriteExt::write_all(&mut program, format!("{}last words\n", "a line\n".repeat(1 << 15)).as_bytes())).await??;
        screen.wait_until(|contents| contents.contains("last words")).await.map(drop)
    })
    .await
}

#[tokio::test]
async fn a_process_has_one_set_of_status_lines_and_writes_to_every_terminal() -> Result<(), Box<dyn Error>> {
    on_a_terminal(async {
        let ((mut screen, peer), (mut other, second)) = (Emulator::open(8, 40)?, Emulator::open(8, 40)?);
        let lines = StatusLines::open(peer.as_fd())?;
        assert_eq!(StatusLines::open(second.as_fd()).map(drop).map_err(|failure| failure.source.kind()), Err(ErrorKind::ResourceBusy), "a second set of lines");
        lines.show([status("api", "builds", None)]);
        writeln!(lines.writer(second.as_fd(), "")?, "elsewhere")?;
        other.shows(&["elsewhere"]).await?;
        screen.shows(&["api  builds  0s"]).await?;
        let paused = lines.pause()?;
        drop(lines);
        let reopened = StatusLines::open(second.as_fd())?;
        reopened.show([status("worker", "builds", None)]);
        writeln!(reopened.writer(second.as_fd(), "")?, "after the pause")?;
        drop(paused);
        other.shows(&["elsewhere", "after the pause", "worker  builds  0s"]).await?;
        drop(reopened);
        other.shows(&["elsewhere", "after the pause"]).await
    })
    .await
}

#[test]
fn without_a_terminal_output_stays_as_printed_and_status_lines_are_left_out() -> Result<(), Box<dyn Error>> {
    let (mut printed, stream) = io::pipe()?;
    let lines = StatusLines::open(stream.as_fd())?;
    lines.show([status("api", "builds", None)]);
    let mut writer = lines.writer(stream.as_fd(), "api | ")?;
    let paused = lines.pause()?;
    write!(writer, "\x1b[31mred\x1b[m\nunfinished")?;
    drop(writer);
    drop(paused);
    drop(lines);
    drop(stream);
    let mut text = String::new();
    printed.read_to_string(&mut text)?;
    assert_eq!(text, "api | \x1b[31mred\x1b[m\napi | unfinished\n");
    Ok(())
}

#[rstest]
#[case::through_std(|program: &mut LineWriter, text: &[u8]| Write::write_all(program, text))]
#[case::through_tokio(|program: &mut LineWriter, text: &[u8]| AsyncWriteExt::write_all(program, text).now_or_never().ok_or(ErrorKind::WouldBlock)?)]
fn a_pipe_that_stands_still_stops_no_program_and_loses_nothing(#[case] write: fn(&mut LineWriter, &[u8]) -> io::Result<()>) -> Result<(), Box<dyn Error>> {
    let text = "a line\n".repeat(1 << 15);
    let (reader, stream) = io::pipe()?;
    let lines = StatusLines::open(stream.as_fd())?;
    let mut program = lines.writer(stream.as_fd(), "")?;
    drop(stream);
    let (finished, outcome) = mpsc::channel();
    let output = text.clone();
    thread::spawn(move || finished.send(write(&mut program, output.as_bytes())));
    outcome.recv_timeout(DEADLINE)??;
    let reading = thread::spawn(move || io::read_to_string(reader));
    drop(lines);
    let read = reading.join().map_err(|_| "the reader panicked")??;
    assert!(read == text, "{} of {} bytes arrived in their order", read.len(), text.len());
    Ok(())
}

#[tokio::test]
async fn a_stopped_or_panicking_program_leaves_no_status_lines_behind() -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let lines = StatusLines::open(io::stderr().as_fd())?;
        lines.show([status("api", "builds", None)]);
        assert_eq!(spawn_blocking(|| io::stdin().read(&mut [0])).await??, 1, "broken");
        return Ok(());
    };
    let (mut screen, peer) = Emulator::open(12, 80)?;
    let mut child = command.process_group(0).env("TERM", "xterm").env("RUST_BACKTRACE", "0").stdin(Stdio::piped()).stderr(peer.try_clone()?).spawn()?;
    drop(command);
    let input = child.stdin.take().ok_or("missing input")?;
    let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the program already exited")?;
    screen.shows(&["api  builds  0s"]).await?;

    kill_process(pid, Signal::TSTP)?;
    let stopping = async {
        while waitpid(Some(pid), WaitOptions::UNTRACED | WaitOptions::NOHANG)?.is_none_or(|(_, status)| !status.stopped()) {
            sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, stopping).await??;
    screen.shows(&[]).await?;
    kill_process(pid, Signal::CONT)?;
    screen.shows(&["api  builds  0s"]).await?;

    drop(input);
    timeout(DEADLINE, child.wait()).await??;
    screen.wait_until(|contents| contents.contains("broken") && !contents.contains("api")).await?;
    drop(peer);
    Ok(())
}
