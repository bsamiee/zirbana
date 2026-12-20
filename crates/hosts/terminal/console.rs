use core::future::pending;
use core::pin::pin;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;

use rustix::param::page_size;
use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::TerminalError;
use crate::streams::{Reader, Sink, Writer, write};
use crate::tty::Terminal;

// --- [INTERACTION] ---------------------------------------------------------------------

#[derive(Debug)]
pub struct Console<Stdin = Reader, Stdout = Writer, Stderr = Writer> {
    input: Stdin,
    output: Outputs<Stdout, Stderr>,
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
    pub const fn new(input: Stdin, stdout: Stdout, stderr: Stderr, terminal: Option<Terminal>) -> Self { Self { input, output: Outputs::new(stdout, stderr), terminal } }

    #[must_use]
    pub const fn terminal(&self) -> Option<&Terminal> { self.terminal.as_ref() }
}

impl<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> Console<Stdin, Stdout, Stderr> {
    pub async fn interact<Value, Error>(
        self,
        destination: impl AsyncWrite,
        receive: impl AsyncFnOnce(&mut Outputs<Stdout, Stderr>) -> Result<Value, Error>,
        mut resize: impl AsyncFnMut(Winsize) -> Result<(), Error>,
        failed: impl Fn(TerminalError) -> Error,
    ) -> Result<Value, Error> {
        let Self { input, mut output, terminal } = self;
        let mut raw = terminal.as_ref().map(Terminal::raw).transpose().map_err(&failed)?;
        let sending = async {
            match send_input(input, destination).await {
                Err(TerminalError::SendInput(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => (),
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

async fn send_input(source: impl AsyncRead, destination: impl AsyncWrite) -> Result<(), TerminalError> {
    let (mut source, mut destination) = (pin!(source), pin!(destination));
    let mut buffer = Vec::with_capacity(page_size());
    loop {
        match source.read_buf(&mut buffer).await {
            Ok(0) => return destination.shutdown().await.map_err(TerminalError::SendInput),
            Ok(_) => write(&mut destination, &buffer).await.map_err(TerminalError::SendInput)?,
            Err(error) if error.kind() == ErrorKind::Interrupted => (),
            Err(error) => return Err(TerminalError::ReadInput(error)),
        }
        buffer.clear();
    }
}

// --- [OUTPUT] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Outputs<Stdout, Stderr> {
    stdout: Sink<Stdout>,
    stderr: Sink<Stderr>,
}

impl<Stdout, Stderr> Outputs<Stdout, Stderr> {
    #[must_use]
    pub const fn new(stdout: Stdout, stderr: Stderr) -> Self { Self { stdout: Sink::new(stdout), stderr: Sink::new(stderr) } }

    #[must_use]
    pub const fn any_closed(&self) -> bool { self.stdout.is_closed() || self.stderr.is_closed() }

    #[must_use]
    pub const fn all_closed(&self) -> bool { self.stdout.is_closed() && self.stderr.is_closed() }
}

impl<Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin> Outputs<Stdout, Stderr> {
    pub async fn stdout(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { self.stdout.write(bytes).await.map_err(TerminalError::WriteOutput) }

    pub async fn stderr(&mut self, bytes: &[u8]) -> Result<(), TerminalError> { self.stderr.write(bytes).await.map_err(TerminalError::WriteError) }
}
