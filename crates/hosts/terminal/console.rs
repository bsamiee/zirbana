use core::ops::ControlFlow;
use core::pin::{Pin, pin};
use std::{error::Report, io, os::fd::AsFd};

use futures::{Stream, TryStreamExt, future::OptionFuture};
use rustix::termios::Winsize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, empty};

use crate::process::{ignore_closed, is_closed};
use crate::raw_mode::{RawGuard, Terminal};
use crate::standard_streams::{Reader, Writer};
use crate::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(rename_all = "lowercase"))]
#[display(rename_all = "lowercase")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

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

    pub async fn write(&mut self, stream: OutputStream, bytes: impl AsRef<[u8]>) -> Result<(), TerminalError> {
        let (output, operation) = match stream {
            OutputStream::Stdout => (&mut self.stdout, "write standard output"),
            OutputStream::Stderr => (&mut self.stderr, "write standard error"),
        };
        let Some(writer) = output else { return Ok(()) };
        let written = write_and_flush(writer, bytes.as_ref()).await.inspect_err(|_| *output = None);
        match self.terminal {
            None => written.map_err(during(operation)),
            Some(_) => {
                let shown = ignore_closed(written).map_err(during(operation));
                shown.unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not write to the terminal"));
                Ok(())
            }
        }
    }

    pub async fn relay<Bytes: AsRef<[u8]>, Error: From<TerminalError>>(&mut self, frames: impl Stream<Item = Result<(OutputStream, Bytes), Error>>) -> Result<ControlFlow<()>, Error> {
        let mut frames = pin!(frames);
        while let Some((stream, bytes)) = frames.try_next().await? {
            match self.write(stream, bytes).await {
                Err(left) if is_closed(&left.source) => return Ok(ControlFlow::Break(())),
                written => written?,
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    // --- [SESSIONS]

    pub async fn interact<Value, Error: From<TerminalError>>(
        mut self,
        destination: impl AsyncWrite,
        receive: impl AsyncFnOnce(&mut Self) -> Result<Value, Error>,
        mut resize: impl AsyncFnMut(Winsize),
    ) -> Result<Value, Error> {
        let input = self.input.take();
        let mut raw = self.terminal.as_ref().map(Terminal::raw).transpose()?;
        let resizing = async {
            let Some(raw) = &mut raw else { return Ok::<_, TerminalError>(()) };
            loop {
                resize(raw.resized().await?).await;
            }
        };
        let attending = async {
            tokio::select! {
                biased;
                ended = receive(&mut self) => ended,
                Err(failure) = resizing => Err(failure.into()),
            }
        };
        let value = while_sending(Some((input.unwrap_or_else(|| Box::pin(empty())), destination)), attending).await??;
        raw.map_or(Ok(()), RawGuard::restore)?;
        Ok(value)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn while_sending<Received>(sent: Option<(impl AsyncRead, impl AsyncWrite)>, receiving: impl Future<Output = Received>) -> Result<Received, TerminalError> {
    tokio::select! {
        biased;
        received = receiving => Ok(received),
        Some(Err(failure)) = OptionFuture::from(sent.map(|(input, destination)| copy_input(input, destination))) => Err(failure),
    }
}

async fn copy_input(input: impl AsyncRead, destination: impl AsyncWrite) -> Result<(), TerminalError> {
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
