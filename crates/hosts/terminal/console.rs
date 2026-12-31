use core::pin::{Pin, pin};
use core::{future::pending, ops::ControlFlow};
use std::{error::Report, io, os::fd::AsFd};

use futures::future::Either;
use futures::{Stream, TryStreamExt};
use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, empty};

use crate::process::ignore_closed;
use crate::raw_mode::{RawGuard, Terminal};
use crate::standard_streams::{Reader, Writer};
use crate::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct Console<'caller> {
    #[debug(skip)]
    pub input: Option<Pin<Box<dyn AsyncRead + Send + 'caller>>>,
    #[debug(skip)]
    pub stdout: Option<Box<dyn AsyncWrite + Unpin + Send + 'caller>>,
    #[debug(skip)]
    pub stderr: Option<Box<dyn AsyncWrite + Unpin + Send + 'caller>>,
    pub terminal: Option<Terminal>,
}

impl<'caller> Console<'caller> {
    // --- [CONSTRUCTION]

    pub fn stdio() -> Result<Self, TerminalError> {
        let terminal = Terminal::open(io::stdin().as_fd(), io::stdout().as_fd())?;
        Ok(Self { terminal, ..Self::new(Writer::stdout()?, Writer::stderr()?).with_input(Reader::stdin()?) })
    }

    pub fn new(stdout: impl AsyncWrite + Unpin + Send + 'caller, stderr: impl AsyncWrite + Unpin + Send + 'caller) -> Self {
        Self { input: None, stdout: Some(Box::new(stdout)), stderr: Some(Box::new(stderr)), terminal: None }
    }

    pub fn with_input(self, input: impl AsyncRead + Send + 'caller) -> Self { Self { input: Some(Box::pin(input)), ..self } }

    // --- [OUTPUT]

    pub const fn has_closed_stream(&self) -> bool { self.terminal.is_none() && (self.stdout.is_none() || self.stderr.is_none()) }

    pub async fn write<Bytes: AsRef<[u8]>>(&mut self, frame: Either<Bytes, Bytes>) -> Result<(), TerminalError> {
        let (stream, operation) = match &frame {
            Either::Left(_) => (&mut self.stdout, "write standard output"),
            Either::Right(_) => (&mut self.stderr, "write standard error"),
        };
        let Some(writer) = stream else { return Ok(()) };
        let written = write_and_flush(writer, frame.into_inner().as_ref()).await.inspect_err(|_| *stream = None);
        match ignore_closed(written).map_err(during(operation)) {
            Err(error) if self.terminal.is_some() => {
                tracing::error!(error = %Report::new(error), "could not write to the terminal");
                Ok(())
            }
            written => written,
        }
    }

    pub async fn relay<Bytes: AsRef<[u8]>, Error: From<TerminalError>>(&mut self, frames: impl Stream<Item = Result<Either<Bytes, Bytes>, Error>>) -> Result<ControlFlow<()>, Error> {
        let mut frames = pin!(frames);
        while let Some(frame) = frames.try_next().await? {
            self.write(frame).await?;
            if self.has_closed_stream() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    // --- [SESSIONS]

    pub async fn interact<Value, Error>(
        mut self,
        destination: impl AsyncWrite,
        receive: impl AsyncFnOnce(&mut Self) -> Result<Value, Error>,
        mut resize: impl AsyncFnMut(Winsize) -> Result<(), Error>,
        failed: impl Fn(TerminalError) -> Error,
    ) -> Result<Value, Error> {
        let input = self.input.take().unwrap_or_else(|| Box::pin(empty()));
        let mut raw = self.terminal.as_ref().map(Terminal::raw).transpose().map_err(&failed)?;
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
            result = receive(&mut self) => result,
            result = sending => result,
            result = resizing => result,
        };
        ended.and_then(|value| raw.map_or(Ok(()), RawGuard::restore).map(|()| value).map_err(failed))
    }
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
    ignore_closed(sent).map_err(during("send input to the attached process"))
}

async fn write_and_flush(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
