use core::future::pending;
use core::pin::pin;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;

use rustix::param::page_size;
use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::errors::{Operation, TerminalError};
use crate::raw_mode::Terminal;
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
        tokio::select! {
            biased;
            result = receive(&mut output) => result,
            result = sending => result,
            result = resizing => result,
        }
    }
}

#[derive(Debug)]
pub struct OutputStreams<Stdout, Stderr> {
    stdout: Destination<Stdout>,
    stderr: Destination<Stderr>,
}

impl<Stdout, Stderr> OutputStreams<Stdout, Stderr> {
    #[must_use]
    pub const fn new(stdout: Stdout, stderr: Stderr) -> Self { Self { stdout: Destination::new(stdout), stderr: Destination::new(stderr) } }

    #[must_use]
    pub const fn any_closed(&self) -> bool { self.stdout.is_closed() || self.stderr.is_closed() }

    #[must_use]
    pub const fn all_closed(&self) -> bool { self.stdout.is_closed() && self.stderr.is_closed() }
}

impl<Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> OutputStreams<Stdout, Stderr> {
    pub async fn stdout(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { self.stdout.write(bytes).await.map_err(|source| Operation::WriteOutput.failure(source)) }

    pub async fn stderr(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { self.stderr.write(bytes).await.map_err(|source| Operation::WriteError.failure(source)) }
}

#[derive(Debug)]
struct Destination<Writer>(Option<Writer>);

impl<Writer> Destination<Writer> {
    const fn new(writer: Writer) -> Self { Self(Some(writer)) }

    const fn is_closed(&self) -> bool { self.0.is_none() }
}

impl<Writer: AsyncWrite + Unpin> Destination<Writer> {
    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.0 {
            Some(writer) => write(writer, bytes).await.inspect_err(|_| self.0 = None).or_else(|error| (error.kind() == ErrorKind::BrokenPipe).ok_or(error)),
            None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn send_input(source: impl AsyncRead, destination: impl AsyncWrite) -> Result<(), TerminalError> {
    let (mut source, mut destination) = (pin!(source), pin!(destination));
    let mut buffer = Vec::with_capacity(page_size());
    loop {
        match source.read_buf(&mut buffer).await {
            Ok(0) => return destination.shutdown().await.map_err(|error| Operation::SendInput.failure(error)),
            Ok(_) => write(&mut destination, &buffer).await.map_err(|error| Operation::SendInput.failure(error))?,
            Err(error) if error.kind() == ErrorKind::Interrupted => (),
            Err(error) => return Err(Operation::ReadInput.failure(error)),
        }
        buffer.clear();
    }
}

async fn write(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
