use core::time::Duration;
use std::error::Report;
use std::io::{self, Write};
use std::path::Path;

use jsonrpsee_types::Id;
use rustix::process::{Resource, Rlimit};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use zirbana_docker::endpoint::local;
use zirbana_docker::project::SessionHome;
use zirbana_docker::sweep::{removed, unlink_socket};
use zirbana_document::host::SYSTEM;
use zirbana_document::session::Label;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_session::server::LeasePolicy;
use zirbana_session::protocol::response;

use super::{SessionError, SessionOperation, Started, VERSION, internal, runtime, settled};
use crate::error::DeploymentError;
use crate::host::{locked, processors, tried};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn serve(home: &Path, due: Duration, idle: Duration) -> Result<(), SessionError> {
    let reported = |outcome| writeln!(io::stdout().lock(), "{}", response::<Started>(outcome, Id::Null)).map_err(DeploymentError::from);
    let failed = |error: SessionError| {
        reported(Err(internal(&error))).err().into_iter().for_each(|unwritten| tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start"));
        error
    };
    rustix::process::setsid().map_err(|errno| failed(SessionError::Io { operation: SessionOperation::Detach, source: errno.into() }))?;
    let home = EngineHome::User(home);
    let (socket, lock) = (kept(home, Own::Socket { version: VERSION }), kept(home, Own::SessionLock { version: VERSION }));
    let files = rustix::process::getrlimit(Resource::Nofile);
    let raised = rustix::process::setrlimit(Resource::Nofile, Rlimit { current: files.maximum, ..files });
    raised.map_err(|errno| failed(SessionError::Io { operation: SessionOperation::Files, source: errno.into() }))?;
    let held = tried(&lock, fs_err::File::try_lock).map_err(|error| failed(error.into()))?.ok_or_else(|| failed(SessionError::Locked { lock }))?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(|error| failed(error.into()))?);
    let outcome = runtime.block_on(async {
        let listening = async {
            let owner = SessionHome::new(home).map_err(DeploymentError::from)?;
            let reached = local(SYSTEM, home).await.map_err(DeploymentError::from)?;
            let docker = reached.ok_or_else(|| DeploymentError::from(zirbana_docker::endpoint::stopped(SYSTEM, home)))?;
            let signals = (signal(SignalKind::terminate()), signal(SignalKind::hangup()));
            let unbound = |source| SessionError::Io { operation: SessionOperation::Listen(socket.clone()), source };
            let (terminate, hangup) = (signals.0.map_err(unbound)?, signals.1.map_err(unbound)?);
            unlink_socket(&socket).await.map_err(DeploymentError::from)?;
            removed(&docker, &owner, None, bound).await.map_err(DeploymentError::from)?;
            Ok::<_, SessionError>((UnixListener::bind(&socket).map_err(unbound)?, docker, owner, terminate, hangup))
        };
        let (listener, docker, owner, mut terminate, mut hangup) = listening.await.map_err(failed)?;
        let guard = kept(home, Own::SocketLock { version: VERSION });
        let stopping = async {
            tokio::select! {
                _ = terminate.recv() => (),
                _ = hangup.recv() => (),
            }
            locked(guard.clone(), fs_err::File::lock).await.map_err(SessionError::from)
        };
        let clean = async |label: &Label| removed(&docker, &owner, Some(label.as_ref()), bound).await.map_err(DeploymentError::from).inspect(|()| tracing::info!(%label, "removed its objects"));
        let idle_lock = async || locked(guard.clone(), fs_err::File::lock).await.map_err(SessionError::from);
        let running = async {
            reported(Ok(Started::Listening))?;
            zirbana_session::server::serve(listener, LeasePolicy { grace: due, idle }, clean, idle_lock, stopping).await
        };
        let (held, outcome) = match running.await {
            Ok(held) => (held, Ok(())),
            Err(error) => match locked(guard, fs_err::File::lock).await {
                Ok(held) => (held, Err(error)),
                Err(failure) => return settled(Err(error), [failure]),
            },
        };
        let (unlinked, reaped) = tokio::join!(unlink_socket(&socket), removed(&docker, &owner, None, bound));
        drop(held);
        settled(outcome, unlinked.err().map(DeploymentError::from).into_iter().chain(reaped.err().map(DeploymentError::from)))
    });
    runtime.shutdown_background();
    drop(held);
    outcome
}
