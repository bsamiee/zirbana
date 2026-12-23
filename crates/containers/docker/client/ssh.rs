use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::either::Either;
use zirbana_ssh::commands::{Privilege, Process};
use zirbana_ssh::forwarding::Target;
use zirbana_ssh::{Client, SshError};

use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::transport::DialError;
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Channels {
    without_forwarding: Arc<AtomicBool>,
    sessions: Arc<Semaphore>,
}

impl Default for Channels {
    fn default() -> Self { Self { without_forwarding: Arc::default(), sessions: Arc::new(Semaphore::new(8)) } }
}

impl Channels {
    pub(super) async fn dial(&self, client: &Client) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> {
        if self.without_forwarding.load(Ordering::Relaxed) {
            return self.command(client).await.map(Either::Right);
        }
        match client.direct(Target::Unix(PathBuf::from(SYSTEM_SOCKET))).await {
            Ok(stream) => Ok(Either::Left(stream)),
            Err(source @ SshError::ChannelOpen { .. }) if !source.is_resource_shortage() => {
                let stream = self.command(client).await?;
                self.without_forwarding.store(true, Ordering::Relaxed);
                Ok(Either::Right(stream))
            }
            Err(source) => Err(source.into()),
        }
    }

    async fn command(&self, client: &Client) -> Result<CommandStream, DockerError> {
        let session = self.sessions.clone().acquire_owned().await.map_err(io::Error::other)?;
        let process = client.process(["docker", "system", "dial-stdio"], Privilege::User).await?.fail_on_exit_status();
        Ok(CommandStream { process, _session: session })
    }
}

struct CommandStream {
    process: Process,
    _session: OwnedSemaphorePermit,
}

impl AsyncRead for CommandStream {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_read(task, output).map_err(ended) }
}

impl AsyncWrite for CommandStream {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.process).poll_write(task, bytes).map_err(ended) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_flush(task).map_err(ended) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_shutdown(task).map_err(ended) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ended(source: io::Error) -> io::Error { source.downcast::<SshError>().map_or_else(core::convert::identity, |source| io::Error::other(DialError::new(source.into()))) }
