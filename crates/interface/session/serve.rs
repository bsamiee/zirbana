use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::error::Report;
use std::path::Path;

use futures::future::OptionFuture;
use futures::stream::{self, FuturesUnordered};
use futures::{SinkExt, StreamExt};
use jsonrpsee_types::{ErrorObject, ErrorObjectOwned, Id, Response, ResponsePayload};
use nonempty_collections::NEVec;
use rustix::process::{Resource, Rlimit};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::Framed;
use zirbana_deployment::{DeploymentError, Printed, VERSION, codec, locked, printed, processors, tried};
use zirbana_docker::{Docker, DockerError, SessionHome, local, removed, unlink_socket};
use zirbana_document::{HoldParams, Label, SYSTEM, ServeMethod};
use zirbana_plan::{EngineHome, Own, kept};

use crate::labels::Counts;
use crate::{Operation, SessionError, decoded, internal, refusal, requested, response, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn serve(home: &Path, due: Duration, idle: Duration) -> Result<(), SessionError> {
    let reported = |payload: ResponsePayload<'_, &str>| printed(Printed::Start, format!("{}\n", Response::new(payload, Id::Null)).as_bytes());
    let failed = |error: SessionError| {
        reported(ResponsePayload::error(internal(&error))).err().into_iter().for_each(|unwritten| tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start"));
        error
    };
    rustix::process::setsid().map_err(|errno| failed(SessionError::Io { operation: Operation::Detach, source: errno.into() }))?;
    let home = EngineHome::User(home);
    let (socket, lock) = (kept(home, Own::Socket { version: VERSION }), kept(home, Own::SessionLock { version: VERSION }));
    let files = rustix::process::getrlimit(Resource::Nofile);
    let raised = rustix::process::setrlimit(Resource::Nofile, Rlimit { current: files.maximum, ..files });
    raised.map_err(|errno| failed(SessionError::Io { operation: Operation::Files, source: errno.into() }))?;
    let held = tried(&lock, fs_err::File::try_lock).map_err(|error| failed(error.into()))?.ok_or_else(|| failed(SessionError::Locked { lock }))?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(|error| failed(error.into()))?);
    let outcome = runtime.block_on(async {
        let failed_cleanup = |failures: NEVec<DockerError>| failures.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not remove an object of a session"));
        let listening = async {
            let owner = SessionHome::new(home).map_err(DeploymentError::from)?;
            let reached = local(SYSTEM, home).await.map_err(DeploymentError::from)?;
            let docker = reached.ok_or_else(|| DeploymentError::from(zirbana_docker::stopped(SYSTEM, home)))?;
            let signals = (signal(SignalKind::terminate()), signal(SignalKind::hangup()));
            let unbound = |source| SessionError::Io { operation: Operation::Listen(socket.clone()), source };
            let (terminate, hangup) = (signals.0.map_err(unbound)?, signals.1.map_err(unbound)?);
            unlink_socket(&socket).await.map_err(DeploymentError::from)?;
            removed(&docker, &owner, None, bound).await.err().into_iter().for_each(failed_cleanup);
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
        let running = async {
            reported(ResponsePayload::success("listening"))?;
            tokio::select! {
                outcome = served(listener, &docker, &owner, home, bound, Counts::new(Instant::now().into_std(), due, idle)) => outcome,
                taken = stopping => taken,
            }
        };
        let outcome = running.await;
        let guarding = OptionFuture::from(outcome.is_err().then(|| locked(guard, fs_err::File::lock))).await.transpose();
        let unlinked = unlink_socket(&socket).await.map_err(DeploymentError::from).map_err(SessionError::from);
        removed(&docker, &owner, None, bound).await.err().into_iter().for_each(failed_cleanup);
        outcome.map(drop).and(guarding.map(drop).map_err(SessionError::from)).and(unlinked)
    });
    runtime.shutdown_background();
    drop(held);
    outcome
}

async fn served(listener: UnixListener, docker: &Docker, owner: &SessionHome, home: EngineHome<'_>, bound: NonZero<usize>, initial_counts: Counts) -> Result<fs_err::File, SessionError> {
    let ((hold, pending_holds), (close, closed_labels)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let asked = |line: &str| -> (Id<'static>, Result<Label, ErrorObjectOwned>) {
        let (id, parsed) = requested::<ServeMethod>(line);
        (id.into_owned(), parsed.and_then(|(ServeMethod::Hold, params)| decoded::<HoldParams>(params.as_deref()).map(|HoldParams { label }| label)))
    };
    let granted = async |label: Label| -> Result<Label, ErrorObjectOwned> {
        let (reply, replied) = oneshot::channel();
        match hold.send((label.clone(), reply)) {
            Ok(()) | Err(SendError(_)) => (),
        }
        replied.await.map(|()| label).map_err(|error| internal(&error))
    };
    let connected = async |mut connection: UnixStream| {
        let replies = stream::unfold(Some(Framed::new(&mut connection, codec())), async |current| {
            let mut lines = current?;
            let (mut lines, id, outcome) = match lines.next().await?.map_err(refusal) {
                Ok(line) => {
                    let (id, outcome) = asked(&line);
                    Some((lines, id, outcome))
                }
                Err(Ok(code)) => Some((Framed::from_parts(lines.into_parts()), Id::Null, Err(code.into()))),
                Err(Err(error)) => {
                    tracing::warn!(error = %Report::new(error), "could not read a connection");
                    None
                }
            }?;
            let (held_label, answer) = match outcome {
                Ok(label) => (Some(label.clone()), granted(label).await),
                refused @ Err(ErrorObject { .. }) => (None, refused),
            };
            let next = match lines.send(response(answer, id)).await {
                Ok(()) => Some(lines),
                Err(error) => {
                    tracing::warn!(error = %Report::new(error), "could not answer a connection");
                    None
                }
            };
            Some((held_label, next))
        });
        let labels = replies.filter_map(core::future::ready).collect::<Vec<_>>().await;
        match close.send(labels) {
            Ok(()) | Err(SendError(_)) => (),
        }
    };
    let guard = kept(home, Own::SocketLock { version: VERSION });
    let remove = async |label: Label| {
        match removed(docker, owner, Some(label.as_ref()), bound).await {
            Ok(()) => tracing::info!(%label, "removed its objects"),
            Err(failures) => NEVec::<DockerError>::iter(&failures).for_each(|failure| tracing::error!(%label, failure = %Report::new(failure), "could not remove an object")),
        }
        label
    };
    let initial = (initial_counts, Vec::new(), FuturesUnordered::new(), FuturesUnordered::new(), None, pending_holds, closed_labels);
    let events = stream::try_unfold(initial, async |(counts, mut waiting, mut connections, mut removals, mut exiting, mut holds, mut closes)| {
        let wake = counts.next().filter(|&at| exiting.is_none() || !counts.idle(at));
        let (counts, exiting, exited) = tokio::select! {
            accepted = listener.accept() => {
                connections.push(connected(accepted.map_err(|source| SessionError::Io { operation: Operation::Accept, source })?.0));
                (counts, exiting, None)
            }
            Some(()) = connections.next() => (counts, exiting, None),
            Some((label, reply)) = holds.recv() => {
                tracing::info!(%label, "held");
                let counts = counts.held(&label);
                waiting.push((label, reply));
                (counts, exiting, None)
            }
            Some(labels) = closes.recv() => {
                let now = Instant::now().into_std();
                (labels.iter().fold(counts, |open, label| open.closed(label, now)), exiting, None)
            }
            Some(label) = removals.next() => (counts.removed(&label, Instant::now().into_std()), exiting, None),
            Some(taken) = OptionFuture::from(exiting.as_mut()) => (counts, None, Some(taken?)),
            Some(()) = OptionFuture::from(wake.map(|at| time::sleep_until(Instant::from_std(at)))) => (counts, exiting, None),
        };
        let now = Instant::now().into_std();
        let (counts, due) = counts.due(now);
        removals.extend(due.into_iter().map(remove));
        waiting.extract_if(.., |(label, _)| !counts.removing(label)).for_each(|(_, reply)| match reply.send(()) {
            Ok(()) | Err(()) => (),
        });
        let (exiting, done) = match (exited, counts.idle(now), exiting) {
            (Some(taken), true, _) => (None, Some(taken)),
            (None, true, None) => (Some(Box::pin(locked(guard.clone(), fs_err::File::lock))), None),
            (_, _, pending) => (pending, None),
        };
        Ok::<_, SessionError>(Some((done, (counts, waiting, connections, removals, exiting, holds, closes))))
    });
    pin!(events.filter_map(async |outcome| outcome.transpose()).fuse()).select_next_some().await
}
