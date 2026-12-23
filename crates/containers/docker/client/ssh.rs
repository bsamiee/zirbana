use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::either::Either;
use zirbana_ssh::commands::Process;
use zirbana_ssh::forwarding::Target;
use zirbana_ssh::{Client, SshError};

use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::transport::DialError;
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(super) struct Channels(Arc<AtomicBool>);

impl Channels {
    pub(super) async fn dial(&self, client: &Client) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> {
        let Self(without_forwarding) = self;
        let command = async || Ok(CommandStream(client.process(["docker", "system", "dial-stdio"]).await?.fail_on_exit_status()));
        if without_forwarding.load(Ordering::Relaxed) {
            return command().await.map(Either::Right);
        }
        match client.direct(Target::Unix(PathBuf::from(SYSTEM_SOCKET))).await {
            Err(source @ SshError::ChannelOpen { .. }) if !source.is_resource_shortage() => command().await.map(Either::Right).inspect(|_| without_forwarding.store(true, Ordering::Relaxed)),
            opened => Ok(Either::Left(opened?)),
        }
    }
}

struct CommandStream(Process);

impl AsyncRead for CommandStream {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_read(task, output).map_err(ended) }
}

impl AsyncWrite for CommandStream {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.0).poll_write(task, bytes).map_err(ended) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_flush(task).map_err(ended) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_shutdown(task).map_err(ended) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ended(source: io::Error) -> io::Error { source.downcast::<SshError>().map_or_else(core::convert::identity, |source| io::Error::other(DialError::new(source.into()))) }
