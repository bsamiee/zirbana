use core::fmt;
use core::pin::Pin;
use core::sync::atomic::{AtomicU8, Ordering};
use core::task::{Context, Poll};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::either::Either;
use zirbana_ssh::forwarding::Target;
use zirbana_ssh::{Client, SshError};

use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::transport::DialError;
use crate::errors::DockerError;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECT: u8 = 1 << 0;
const COMMAND: u8 = 1 << 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    mode: AtomicU8,
    on_command: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl fmt::Debug for State {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("State").field("mode", &self.mode).finish_non_exhaustive() }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Channels(Arc<State>);

impl Channels {
    pub(super) fn allows_idle(&self) -> bool { self.0.mode.load(Ordering::Acquire) == DIRECT }

    fn uses_command(&self) -> bool { self.0.mode.load(Ordering::Acquire) & COMMAND != 0 }

    pub(super) fn on_command(&self, evict: impl FnOnce() + Send + 'static) { *self.0.on_command.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(evict)); }

    fn mark_command(&self) {
        if self.0.mode.fetch_or(COMMAND, Ordering::AcqRel) & COMMAND == 0
            && let Some(evict) = self.0.on_command.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            evict();
        }
    }

    pub(super) async fn dial(&self, client: &Client) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<>, bool), DockerError> {
        if !self.uses_command() {
            match client.direct(Target::Unix(PathBuf::from(SYSTEM_SOCKET))).await {
                Err(source @ SshError::ChannelOpen { .. }) if !source.is_resource_shortage() => self.mark_command(),
                opened => {
                    let stream = opened?;
                    let reusable = self.0.mode.fetch_or(DIRECT, Ordering::AcqRel) & COMMAND == 0;
                    return Ok((Either::Left(stream), reusable));
                }
            }
        }
        let process = client.process(["docker", "system", "dial-stdio"]).await?;
        Ok((Either::Right(CommandStream(process.fail_on_exit_status())), false))
    }
}

struct CommandStream<Stream>(Stream);

impl<Stream: AsyncRead + Unpin> AsyncRead for CommandStream<Stream> {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_read(task, output).map_err(ended) }
}

impl<Stream: AsyncWrite + Unpin> AsyncWrite for CommandStream<Stream> {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.0).poll_write(task, bytes).map_err(ended) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_flush(task).map_err(ended) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.0).poll_shutdown(task).map_err(ended) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ended(source: io::Error) -> io::Error { source.downcast::<SshError>().map_or_else(core::convert::identity, |source| io::Error::other(DialError::new(source.into()))) }
