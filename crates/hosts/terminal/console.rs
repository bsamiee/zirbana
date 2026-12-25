use core::future::pending;
use core::pin::pin;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;

use rustix::param::page_size;
use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::errors::{Operation, TerminalError};
use crate::raw_mode::{RawGuard, Terminal, unrestored};
use crate::standard_streams::{Reader, Writer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Console<Stdin = Reader, Stdout = Writer, Stderr = Writer> {
    input: Stdin,
    output: OutputStreams<Stdout, Stderr>,
    terminal: Option<Terminal>,
}

impl Console {
    pub fn stdio() -> Result<Self, TerminalError> {
        let terminal = Terminal::open(io::stdin().as_fd(), io::stdout().as_fd())?;
        Ok(Self::new(Reader::stdin()?, Writer::stdout()?, Writer::stderr()?, terminal))
    }
}

impl<Stdin, Stdout, Stderr> Console<Stdin, Stdout, Stderr> {
    #[must_use]
    pub const fn new(input: Stdin, stdout: Stdout, stderr: Stderr, terminal: Option<Terminal>) -> Self { Self { input, output: OutputStreams::new(stdout, stderr), terminal } }

    #[must_use]
    pub const fn terminal(&self) -> Option<&Terminal> { self.terminal.as_ref() }
}

impl<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> Console<Stdin, Stdout, Stderr> {
    pub async fn interact<Value, Error>(
        self,
        destination: impl AsyncWrite,
        receive: impl AsyncFnOnce(&mut OutputStreams<Stdout, Stderr>) -> Result<Value, Error>,
        mut resize: impl AsyncFnMut(Winsize) -> Result<(), Error>,
        failed: impl Fn(TerminalError) -> Error,
    ) -> Result<Value, Error> {
        let Self { input, mut output, terminal } = self;
        let mut raw = terminal.as_ref().map(Terminal::raw).transpose().map_err(&failed)?;
        let sending = async {
            match send_input(input, destination).await {
                Err(TerminalError { operation: Operation::SendInput, source }) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => (),
                sent => sent.map_err(&failed)?,
            }
            pending().await
        };
        let resizing = async {
            let Some(raw) = &mut raw else { return pending().await };
            loop {
                resize(raw.resized().await.map_err(&failed)?).await?;
            }
        };
        let ended = tokio::select! {
            biased;
            result = receive(&mut output) => result,
            result = sending => result,
            result = resizing => result,
        };
        ended.inspect(|_| raw.map_or(Ok(()), RawGuard::restore).unwrap_or_else(unrestored))
    }
}

#[derive(Debug)]
pub struct OutputStreams<Stdout, Stderr> {
    stdout: Option<Stdout>,
    stderr: Option<Stderr>,
}

impl<Stdout, Stderr> OutputStreams<Stdout, Stderr> {
    #[must_use]
    pub const fn new(stdout: Stdout, stderr: Stderr) -> Self { Self { stdout: Some(stdout), stderr: Some(stderr) } }

    #[must_use]
    pub const fn any_closed(&self) -> bool { self.stdout.is_none() || self.stderr.is_none() }

    #[must_use]
    pub const fn all_closed(&self) -> bool { self.stdout.is_none() && self.stderr.is_none() }
}

impl<Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> OutputStreams<Stdout, Stderr> {
    pub fn close_stdout(&mut self) { self.stdout = None; }

    pub async fn stdout(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { deliver(&mut self.stdout, Operation::WriteOutput, bytes).await }

    pub async fn stderr(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { deliver(&mut self.stderr, Operation::WriteError, bytes).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn send_input(input: impl AsyncRead, destination: impl AsyncWrite) -> Result<(), TerminalError> {
    let (mut input, mut destination) = (pin!(input), pin!(destination));
    let mut buffer = Vec::with_capacity(page_size());
    loop {
        match input.read_buf(&mut buffer).await {
            Ok(0) => return destination.shutdown().await.map_err(|source| Operation::SendInput.failure(source)),
            Ok(_) => write(&mut destination, &buffer).await.map_err(|source| Operation::SendInput.failure(source))?,
            Err(source) if source.kind() == ErrorKind::Interrupted => (),
            Err(source) => return Err(Operation::ReadInput.failure(source)),
        }
        buffer.clear();
    }
}

async fn deliver(destination: &mut Option<impl AsyncWrite + Unpin>, writing: Operation, bytes: &[u8]) -> Result<(), TerminalError> {
    let Some(writer) = destination else { return Ok(()) };
    let written = write(writer, bytes).await.inspect_err(|_| *destination = None);
    written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or_else(|| writing.failure(source)))
}

pub(crate) async fn write(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
