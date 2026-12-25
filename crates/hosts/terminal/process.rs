use core::future::{pending, poll_fn};
use core::mem::DropGuard;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker, ready};
use core::time::Duration;
use core::{fmt, iter};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::task::waker_fn;

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, write};
use rustix::process::{Pid, Signal, getpgid, getpgrp, getpid, getsid, kill_process, setsid};
use rustix::termios::{isatty, tcgetpgrp};
use shlex::bytes::Quoter;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, copy};
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio_util::sync::ReusableBoxFuture;

use crate::capture::Capture;
use crate::console::send_input;
use crate::errors::{Operation, TerminalError};
use crate::raw_mode::{Terminal, unrestored};

mod group;

pub use group::Group;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(rename_all = "lowercase"))]
pub enum ExitStatus {
    #[display("exited {_0}")]
    Exited(u32),
    #[display("ended by signal {_0}")]
    Signalled(i32),
}

impl From<std::process::ExitStatus> for ExitStatus {
    fn from(ended: std::process::ExitStatus) -> Self { ended.signal().map_or_else(|| Self::Exited(ended.code().unwrap_or_default().cast_unsigned()), Self::Signalled) }
}

impl From<ExitStatus> for std::process::ExitCode {
    fn from(status: ExitStatus) -> Self {
        match status {
            ExitStatus::Exited(code) => u8::try_from(code).ok(),
            ExitStatus::Signalled(signal) => u8::try_from(signal).ok().and_then(|signal| 128_u8.checked_add(signal)),
        }
        .map_or(Self::FAILURE, Self::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(self, command: impl FnOnce() -> String) -> Result<Vec<u8>, CommandError> {
        match self.status {
            ExitStatus::Exited(0) => Ok(self.stdout),
            status => {
                let mut printed = Capture::default();
                [self.stderr, self.stdout].iter().map(|stream| stream.trim_ascii_end()).find(|text| !text.is_empty()).into_iter().for_each(|text| printed.push(text));
                Err(CommandError { command: command(), status, diagnostic: String::from_utf8_lossy_owned(printed.finish().into()) })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{command}` {status}{}{diagnostic}", if diagnostic.is_empty() { "" } else { ": " })]
pub struct CommandError {
    pub command: String,
    pub status: ExitStatus,
    pub diagnostic: String,
}

// --- [PROCESSES]

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Process({command})")]
pub struct Process<Error> {
    command: String,
    ending: Option<ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>>,
    input: Option<Pin<Box<dyn AsyncWrite + Send + Sync>>>,
    output: Pin<Box<dyn AsyncRead + Send + Sync>>,
    refused: Box<dyn Fn(CommandError) -> Error + Send + Sync>,
    reader: Waker,
    writer: Waker,
    checked: bool,
}

impl<Error> Unpin for Process<Error> {}

impl Process<io::Error> {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let (mut group, output, mut errors) = Group::piped(command.stdin(Stdio::piped()), None)?;
        let input = group.child.stdin.take().ok_or(ErrorKind::NotConnected)?;
        let ending = async move {
            let mut stderr = Capture::default();
            let (status, read) = tokio::join!(biased; group.wait(), copy(&mut errors, &mut stderr));
            let status = status?;
            read?;
            Ok((status.into(), stderr))
        };
        let words = iter::once(command.as_std().get_program()).chain(command.as_std().get_args());
        Ok(Self::new(line(words), input, output, ending, io::Error::other))
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> Process<Error> {
    pub fn new(
        command: String,
        input: impl AsyncWrite + Send + Sync + 'static,
        output: impl AsyncRead + Send + Sync + 'static,
        ending: impl Future<Output = Result<(ExitStatus, Capture), Error>> + Send + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            command,
            ending: Some(ReusableBoxFuture::new(ending)),
            input: Some(Box::pin(input)),
            output: Box::pin(output),
            refused: Box::new(refused),
            reader: Waker::noop().clone(),
            writer: Waker::noop().clone(),
            checked: false,
        }
    }

    pub fn map_err<Mapped: core::error::Error + Send + Sync + 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let failed = map.clone();
        Process { ending: self.ending.map(|ending| ReusableBoxFuture::new(async move { ending.await.map_err(failed) })), refused: Box::new(move |failure| map((self.refused)(failure))), ..self }
    }

    pub fn fail_on_exit_status(self) -> Self { Self { checked: true, ..self } }

    pub async fn success(mut self, input: impl AsyncRead) -> Result<Vec<u8>, Error>
    where Error: From<io::Error> {
        let output = self.collect(input).await?;
        output.success(|| self.command).map_err(self.refused)
    }

    pub async fn output(mut self, input: impl AsyncRead) -> Result<CommandOutput, Error>
    where Error: From<io::Error> {
        self.collect(input).await
    }

    async fn collect(&mut self, input: impl AsyncRead) -> Result<CommandOutput, Error>
    where Error: From<io::Error> {
        let Self { ending, input: writer, output, .. } = self;
        let ending = ending.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))?;
        let receiving = async {
            let mut stdout = Vec::new();
            let (ended, read) = tokio::join!(biased; ending, output.read_to_end(&mut stdout));
            let (status, stderr) = ended?;
            read?;
            Ok(CommandOutput { status, stdout, stderr: stderr.finish().into() })
        };
        converse(input, writer.as_mut(), receiving).await
    }

    fn poll_ending(&mut self) -> Poll<()> {
        let Some(ending) = &mut self.ending else { return Poll::Ready(()) };
        let halves = [&self.reader, &self.writer].map(Waker::clone);
        let waker = waker_fn(move || halves.iter().for_each(Waker::wake_by_ref));
        let ended = ready!(ending.poll(&mut Context::from_waker(&waker)));
        ending.set(async { ended });
        self.input = None;
        Poll::Ready(())
    }

    fn poll_close(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(input) = &mut self.input else { return Poll::Ready(Ok(())) };
        let closed = ready!(input.as_mut().poll_shutdown(cx));
        self.input = None;
        self.writer.wake_by_ref();
        Poll::Ready(closed)
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncRead for Process<Error> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.reader.clone_from(cx.waker());
        let ended = self.poll_ending();
        let held = target.filled().len();
        ready!(self.output.as_mut().poll_read(cx, target))?;
        if !self.checked || target.filled().len() > held || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        drop(ready!(self.poll_close(cx)));
        ready!(ended);
        let Some(mut ending) = self.ending.take() else { return Poll::Ready(Ok(())) };
        let checked = ready!(ending.poll(cx)).and_then(|(status, stderr)| {
            let output = CommandOutput { status, stdout: Vec::new(), stderr: stderr.finish().into() };
            output.success(|| self.command.clone()).map_err(&self.refused)
        });
        Poll::Ready(checked.map(drop).map_err(io::Error::other))
    }
}

impl<Error: core::error::Error + Send + Sync + 'static> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        self.writer.clone_from(cx.waker());
        _ = self.poll_ending();
        self.input.as_mut().map_or_else(|| Poll::Ready(Err(ErrorKind::BrokenPipe.into())), |input| input.as_mut().poll_write(cx, bytes))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.input.as_mut().map_or(Poll::Ready(Ok(())), |input| input.as_mut().poll_flush(cx)) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.writer.clone_from(cx.waker());
        _ = self.poll_ending();
        self.poll_close(cx)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

#[must_use]
pub fn line(words: impl IntoIterator<Item: AsRef<OsStr>>) -> String {
    let words = words.into_iter().collect::<Vec<_>>();
    let quoted = Quoter::new().allow_nul(true).join(words.iter().map(|word| word.as_ref().as_encoded_bytes()));
    String::from_utf8_lossy_owned(quoted.unwrap_or_default())
}

pub(crate) fn start(command: &mut Command) -> io::Result<Child> {
    command.kill_on_drop(true).spawn().map_err(|source| {
        let (program, folder) = (command.as_std().get_program().display(), command.as_std().get_current_dir());
        let within = fmt::from_fn(|out| folder.map_or(Ok(()), |folder| write!(out, " in `{}`", folder.display())));
        io::Error::new(source.kind(), format!("could not start `{program}`{within}: {source}"))
    })
}

fn watch(script: &str, grace: Duration, elevation: &str) -> io::Result<Child> {
    let tenths = grace.as_millis().div_ceil(100).to_string();
    start(Command::new("sh").args(["-c", script, "sh", &tenths, elevation]).current_dir("/").process_group(0).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()))
}

#[must_use]
pub fn is_closed(source: &io::Error) -> bool { matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) }

async fn converse<Received, Error: From<io::Error>>(input: impl AsyncRead, writer: Option<impl AsyncWrite>, receiving: impl Future<Output = Result<Received, Error>>) -> Result<Received, Error> {
    let sending = async {
        if let Some(writer) = writer {
            send_input(input, writer).await.map_err(|failure| failure.source)?;
        }
        pending().await
    };
    tokio::select! {
        biased;
        received = receiving => received,
        failed = sending => failed,
    }
}

// --- [FOREGROUND]

pub async fn run<Stop>(mut command: Command, grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    const PROCESSES: &str = cfg_select! {
        target_os = "linux" =>
            r#"
            processes() {
                for process in /proc/[0-9]*/stat; do
                    read -r process <"$process" || continue
                    parent=${process##*\) ? }
                    echo "${process%% *} ${parent%% *}"
                done
            }"#,
        _ => "processes() { ps -A -o pid= -o ppid=; }",
    };
    const TREE: &str = r#"
        freeze() {
            kill -s STOP -- "$1" || return
            echo "$1"
            processes | while read -r process parent; do test "$parent" != "$1" || freeze "$process"; done
        }
        is_alive() {
            for process in $tree; do kill -s 0 -- "$process" && return; done
            false
        }
        read -r root || exit
        read -r end
        tree=$(freeze "$root") tenths=$1
        kill -s TERM -- $tree
        kill -s CONT -- $tree
        while test "$tenths" -gt 0 && is_alive; do sleep 0.1; tenths=$((tenths - 1)); done
        kill -s KILL -- $(for process in $tree; do freeze "$process"; done)"#;
    let failed = |source: io::Error| Operation::Control("run the command").failure(source);
    let is_hangup_ignored = Command::new("sh").args(["-c", "kill -HUP $$"]).status().await.is_ok_and(|ended| ended.success());
    let caught = (!is_hangup_ignored).then_some(SignalKind::hangup()).into_iter().chain([SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()]);
    let (mut received, mut stopped) = (pin!(wait_for_signal(caught)?), pin!(stopped));
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let give_back = if isatty(&stdout) { Terminal::recover } else { Terminal::restore };
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let watcher = watch(&[PROCESSES, TREE].concat(), grace, "").map_err(failed)?;
    let mut child = start(&mut command).map_err(failed)?;
    let recovering = DropGuard::new(terminal, |held| held.iter().for_each(|held| give_back(held).unwrap_or_else(unrestored)));
    let tree = DropGuard::new(child.id(), |process| process.into_iter().for_each(end));
    let told = child.id().zip(watcher.stdin.as_ref()).map_or(Err(Errno::PIPE), |(process, input)| write(input, format!("{process}\n").as_bytes()));
    told.map_err(|refused| failed(refused.into()))?;
    let status = loop {
        tokio::select! {
            biased;
            ended = child.wait() => break ExitStatus::from(ended.map_err(failed)?),
            reason = &mut stopped => {
                drop(tree);
                drop(child.kill().await);
                return Ok(Err(reason));
            }
            kind = &mut received => child.id().into_iter().for_each(|process| forward(kind, process, controlling.as_ref())),
        }
    };
    drop(watcher);
    _ = DropGuard::dismiss(tree);
    if matches!(status, ExitStatus::Exited(_)) {
        drop(DropGuard::dismiss(recovering));
    }
    Ok(Ok(status))
}

fn forward(kind: SignalKind, command: u32, controlling: Option<&OwnedFd>) {
    let is_from_terminal = match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => [SignalKind::interrupt(), SignalKind::quit()].contains(&kind) && foreground == getpgrp(),
        Some(Err(Errno::IO)) => kind == SignalKind::hangup() && getsid(None) != Ok(getpid()),
        _ => false,
    };
    let is_shared = is_from_terminal && getpgid(Pid::from_raw(command.cast_signed())) == Ok(getpgrp());
    let sent = Signal::from_named_raw(kind.as_raw_value()).filter(|_| !is_shared).map_or(Ok(()), |signal| send(command, signal));
    sent.unwrap_or_else(|error| tracing::error!(%error, "could not forward a signal to the command"));
}

fn end(command: u32) {
    let Ok(mut system) = System::new() else { return };
    let (mut tree, mut started) = (Vec::new(), vec![command]);
    while !started.is_empty() {
        started.iter().for_each(|process| _ = send(*process, Signal::STOP));
        tree.append(&mut started);
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
        let children = system.processes().values().filter(|process| process.parent().is_some_and(|above| tree.contains(&above.as_u32())));
        started = children.map(|process| process.pid().as_u32()).filter(|process| !tree.contains(process)).collect();
    }
    tree.retain(|process| send(*process, Signal::KILL) == Err(Errno::PERM));
    if !tree.is_empty() {
        tracing::error!(processes = ?tree, "could not stop processes the command started as another user");
    }
}

fn send(process: u32, signal: Signal) -> rustix::io::Result<()> { Pid::from_raw(process.cast_signed()).ok_or(Errno::SRCH).and_then(|pid| kill_process(pid, signal)) }

// --- [SIGNALS]

pub fn wait_for_signal(kinds: impl IntoIterator<Item = SignalKind>) -> Result<impl Future<Output = SignalKind> + Send + 'static, TerminalError> {
    let mut listeners = kinds.into_iter().map(|kind| Ok((kind, listen(kind)?))).collect::<Result<Vec<_>, _>>()?;
    Ok(poll_fn(move |cx| listeners.iter_mut().find_map(|(kind, listener)| listener.poll_recv(cx).is_ready().then_some(*kind)).map_or(Poll::Pending, Poll::Ready)))
}

pub(crate) fn listen(kind: SignalKind) -> Result<unix::Signal, TerminalError> { unix::signal(kind).map_err(|source| Operation::Control("listen for signals").failure(source)) }

// --- [DAEMONS]

pub fn detach() -> Result<(), TerminalError> { setsid().map(drop).map_err(|source| Operation::Control("detach the process from its terminal").failure(source)) }

pub fn raise_file_limit() -> Result<(), TerminalError> { rlimit::increase_nofile_limit(u64::MAX).map(drop).map_err(|source| Operation::Control("raise the open-file limit").failure(source)) }
