use core::{future::pending, pin::pin};
use std::{io, os::fd::AsFd};

use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::process::is_closed;
use crate::raw_mode::{RawGuard, Terminal, TerminalError, during};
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
            copy_input(input, destination).await.map_err(&failed)?;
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
        ended.and_then(|value| raw.map_or(Ok(()), RawGuard::restore).map(|()| value).map_err(failed))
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
    pub const fn has_closed_stream(&self) -> bool { self.stdout.is_none() || self.stderr.is_none() }
}

impl<Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> OutputStreams<Stdout, Stderr> {
    pub fn close_stdout(&mut self) { self.stdout = None; }

    pub async fn stdout(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { write_output(&mut self.stdout, "write standard output", bytes).await }

    pub async fn stderr(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { write_output(&mut self.stderr, "write standard error", bytes).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn copy_input(input: impl AsyncRead, destination: impl AsyncWrite) -> Result<(), TerminalError> {
    let (mut input, mut destination) = (pin!(input), pin!(destination));
    let mut buffer = Vec::with_capacity(1 << 13);
    let sent = loop {
        match input.read_buf(&mut buffer).await.map_err(during("read standard input"))? {
            0 => break destination.shutdown().await,
            _ => match write_and_flush(&mut destination, &buffer).await {
                Ok(()) => buffer.clear(),
                failed => break failed,
            },
        }
    };
    sent.or_else(|source| is_closed(&source).ok_or(source)).map_err(during("send input to the attached process"))
}

pub(crate) async fn write_output(destination: &mut Option<impl AsyncWrite + Unpin>, writing: &'static str, bytes: &[u8]) -> Result<(), TerminalError> {
    let Some(writer) = destination else { return Ok(()) };
    let written = write_and_flush(writer, bytes).await.inspect_err(|_| *destination = None);
    written.or_else(|source| is_closed(&source).ok_or(source)).map_err(during(writing))
}

async fn write_and_flush(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
