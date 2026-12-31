use core::future::{pending, poll_fn};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, ready};
use core::{iter, mem::DropGuard};
use std::io::{self, ErrorKind};
use std::sync::{Arc, nonpoison::Mutex};
use std::{os::fd::AsFd, process::Stdio};

use rustix::io::ioctl_fionread;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take, copy};
use tokio::process::{Child, Command};
use tokio_util::io::simplex::{self, Receiver, Sender};
use tokio_util::sync::ReusableBoxFuture;
use tokio_util::task::AbortOnDropHandle;

use super::supervisor::{Reach, Supervisor};
use super::{CommandError, CommandOutput, ExitStatus, line};
use crate::capture::Capture;
use crate::console::copy_input;

// --- [VALUES] --------------------------------------------------------------------------

const CAPACITY: usize = 1 << 15;

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Process({command})")]
pub struct Process<Error> {
    command: String,
    pub stdin: Sender,
    pub stdout: Receiver,
    ended: Option<ReusableBoxFuture<'static, Result<(ExitStatus, Capture), Error>>>,
    refused: Box<dyn Fn(CommandError) -> Error + Send + Sync>,
}

impl<Error: From<io::Error> + Send + 'static> Process<Error> {
    pub fn spawn(mut command: Command) -> io::Result<Self>
    where Error: From<CommandError> {
        let name = line(iter::chain([command.as_std().get_program()], command.as_std().get_args()));
        command.process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let (mut child, supervisor) = Supervisor::spawn(command, Reach::Group)?;
        let input = child.stdin.take().ok_or(ErrorKind::NotConnected)?;
        let (output, stdout) = simplex::new(CAPACITY);
        let ended = async move {
            let mut stderr = Capture::default();
            let status = receive(&mut child, &supervisor, output, &mut stderr).await?;
            Ok((status, stderr))
        };
        Ok(Self::new(name, input, stdout, ended, Error::from))
    }

    pub fn new(
        command: String,
        input: impl AsyncWrite + Send + 'static,
        stdout: Receiver,
        ended: impl Future<Output = Result<(ExitStatus, Capture), Error>> + Send + 'static,
        refused: impl Fn(CommandError) -> Error + Send + Sync + 'static,
    ) -> Self {
        let (stdin, written) = simplex::new(CAPACITY);
        let relay = Arc::new(Mutex::new(Some(Box::pin(relay_input_until(Some((written, input)), ended)))));
        let ending = DropGuard::new(relay.clone(), |relay| {
            let left = relay.lock().take();
            drop(left);
        });
        let relaying = AbortOnDropHandle::new(tokio::spawn(poll_fn(move |cx| relay.lock().as_mut().map_or(Poll::Pending, |relay| relay.as_mut().poll(cx)))));
        let ended = ReusableBoxFuture::new(async move {
            let _ending = ending;
            relaying.await.map_err(io::Error::from)?
        });
        Self { command, stdin, stdout, ended: Some(ended), refused: Box::new(refused) }
    }

    pub async fn success(mut self, input: impl AsyncRead) -> Result<Vec<u8>, Error> {
        let output = self.collect(input).await?;
        output.success(self.command).map_err(self.refused)
    }

    pub async fn output(mut self, input: impl AsyncRead) -> Result<CommandOutput, Error> { self.collect(input).await }

    async fn collect(&mut self, input: impl AsyncRead) -> Result<CommandOutput, Error> {
        let Self { stdin, stdout, ended, .. } = self;
        let ended = ended.take().ok_or_else(|| io::Error::from(ErrorKind::NotConnected))?;
        let receiving = async {
            let mut output = Vec::new();
            stdout.read_to_end(&mut output).await?;
            let (status, stderr) = ended.await?;
            Ok(CommandOutput { status, stdout: output, stderr: stderr.finish().into() })
        };
        relay_input_until(Some((input, stdin)), receiving).await
    }
}

impl<Error: Send + 'static> Process<Error> {
    pub fn map_err<Mapped: 'static>(self, map: impl Fn(Error) -> Mapped + Clone + Send + Sync + 'static) -> Process<Mapped> {
        let failed = map.clone();
        let ended = self.ended.map(|ended| ReusableBoxFuture::new(async move { ended.await.map_err(failed) }));
        Process { ended, refused: Box::new(move |failure| map((self.refused)(failure))), ..self }
    }
}

impl<Error> AsyncRead for Process<Error>
where io::Error: From<Error>
{
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let previous_length = target.filled().len();
        ready!(Pin::new(&mut self.stdout).poll_read(cx, target))?;
        if target.filled().len() > previous_length || target.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        ready!(Pin::new(&mut self.stdin).poll_shutdown(cx))?;
        let Some(ended) = &mut self.ended else { return Poll::Ready(Ok(())) };
        let ended = ready!(ended.poll(cx));
        self.ended = None;
        let (status, stderr) = ended?;
        let output = CommandOutput { status, stdout: Vec::new(), stderr: stderr.finish().into() };
        output.success(&self.command).map_err(&self.refused)?;
        Poll::Ready(Ok(()))
    }
}

impl<Error> AsyncWrite for Process<Error> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.stdin).poll_write(cx, bytes) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stdin).poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stdin).poll_shutdown(cx) }
}

struct OutputPipe<'exit, Reader> {
    reader: Take<Reader>,
    exited: Option<&'exit AtomicBool>,
}

impl<Reader: AsyncRead + AsFd + Unpin> AsyncRead for OutputPipe<'_, Reader> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, target: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let Self { reader, exited } = &mut *self;
        exited.take_if(|exited| exited.load(Ordering::Acquire)).map_or(Ok(()), |_| ioctl_fionread(reader.get_ref()).map(|queued| reader.set_limit(queued)))?;
        Pin::new(reader).poll_read(cx, target)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn receive(child: &mut Child, supervisor: &Supervisor, stdout: impl AsyncWrite + Unpin, stderr: impl AsyncWrite + Unpin) -> io::Result<ExitStatus> {
    let (output, errors) = child.stdout.take().zip(child.stderr.take()).ok_or(ErrorKind::NotConnected)?;
    let exited = AtomicBool::new(false);
    let waiting = async { supervisor.wait(child).await.inspect(|_| exited.store(true, Ordering::Release)) };
    let (status, output, errors) = tokio::join!(biased; waiting, copy_output(output, stdout, supervisor, &exited), copy_output(errors, stderr, supervisor, &exited));
    output.and(errors).and(status)
}

async fn copy_output(pipe: impl AsyncRead + AsFd + Unpin, mut output: impl AsyncWrite + Unpin, supervisor: &Supervisor, exited: &AtomicBool) -> io::Result<()> {
    copy(&mut OutputPipe { reader: pipe.take(u64::MAX), exited: Some(exited) }, &mut output).await.map(drop).inspect_err(|_| supervisor.kill())
}

pub(super) async fn relay_input_until<Received, Error: From<io::Error>>(
    sent: Option<(impl AsyncRead, impl AsyncWrite)>,
    receiving: impl Future<Output = Result<Received, Error>>,
) -> Result<Received, Error> {
    let sending = async {
        let Some((input, writer)) = sent else { return pending().await };
        copy_input(input, writer).await.map_err(|failure| failure.source)?;
        pending().await
    };
    tokio::select! {
        biased;
        received = receiving => received,
        failed = sending => failed,
    }
}
