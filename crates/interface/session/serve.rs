use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::io::ErrorKind;
use std::path::Path;

use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{ErrorObject, ErrorObjectOwned, Id, Response, ResponsePayload};
use nonempty_collections::NEVec;
use rustix::process::{Resource, Rlimit};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::Framed;
use zirbana_deployment::{DeploymentError, Printed, VERSION, codec, locked, printed, processors, tried};
use zirbana_docker::{Docker, DockerError, endpoint, local, removed};
use zirbana_document::{HoldParams, Label, SYSTEM, ServeMethod};
use zirbana_plan::{EngineHome, Own, kept};

use crate::labels::Counts;
use crate::{Operation, SessionError, decoded, internal, refusal, requested, response, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn serve(home: &Path, due: Duration, idle: Duration) -> Result<(), SessionError> {
    let reported = |payload: ResponsePayload<'_, &str>| printed(Printed::Start, format!("{}\n", Response::new(payload, Id::Null)).as_bytes());
    let failed = |error: SessionError| {
        if let Err(unwritten) = reported(ResponsePayload::error(internal(&error))) {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
        }
        error
    };
    rustix::process::setsid().map_err(|errno| failed(SessionError::Io { operation: Operation::Detach, source: errno.into() }))?;
    let (socket, lock) = (kept(EngineHome::User(home), Own::Socket { version: VERSION }), kept(EngineHome::User(home), Own::SessionLock { version: VERSION }));
    let files = rustix::process::getrlimit(Resource::Nofile);
    let raised = rustix::process::setrlimit(Resource::Nofile, Rlimit { current: files.maximum, ..files });
    raised.map_err(|errno| failed(SessionError::Io { operation: Operation::Files, source: errno.into() }))?;
    let held = tried(&lock, fs_err::File::try_lock).map_err(|error| failed(error.into()))?.ok_or_else(|| failed(SessionError::Locked { lock }))?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(|error| failed(error.into()))?);
    let _exiting = runtime.block_on(async {
        let listening = async {
            let reached = local(SYSTEM, EngineHome::User(home)).await.map_err(DeploymentError::from)?;
            let docker = reached.ok_or_else(|| DeploymentError::from(DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(home)) }))?;
            let unbound = |source| SessionError::Io { operation: Operation::Listen(socket.clone()), source };
            match fs_err::tokio::remove_file(&socket).await {
                Err(absent) if absent.kind() == ErrorKind::NotFound => (),
                removal => removal.map_err(unbound)?,
            }
            Ok::<_, SessionError>((UnixListener::bind(&socket).map_err(unbound)?, docker))
        };
        let (listener, docker) = listening.await.map_err(failed)?;
        reported(ResponsePayload::success("listening"))?;
        served(listener, &docker, home, &socket, bound, Counts::new(Instant::now().into_std(), due, idle)).await
    })?;
    drop(held);
    Ok(())
}

async fn served(listener: UnixListener, docker: &Docker, home: &Path, socket: &Path, bound: NonZero<usize>, mut counts: Counts) -> Result<fs_err::File, SessionError> {
    let ((hold, mut holds), (close, mut closes)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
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
    let connected = async |connection: UnixStream| {
        let (mut lines, mut labels) = (Framed::new(connection, codec()), Vec::new());
        while let Some(line) = lines.next().await {
            let (id, outcome) = match line.map_err(refusal) {
                Ok(line) => asked(&line),
                Err(Ok(code)) => {
                    lines = Framed::from_parts(lines.into_parts());
                    (Id::Null, Err(code.into()))
                }
                Err(Err(error)) => {
                    tracing::warn!(error = %Report::new(error), "could not read a connection");
                    break;
                }
            };
            let answer = match outcome {
                Ok(label) => {
                    labels.push(label.clone());
                    granted(label).await
                }
                refused @ Err(ErrorObject { .. }) => refused,
            };
            if let Err(error) = lines.send(response(answer, id)).await {
                tracing::warn!(error = %Report::new(error), "could not answer a connection");
                break;
            }
        }
        match close.send(labels) {
            Ok(()) | Err(SendError(_)) => (),
        }
    };
    let guard = kept(EngineHome::User(home), Own::SocketLock { version: VERSION });
    let (mut waiting, mut connections, mut removals, mut exiting) = (Vec::new(), FuturesUnordered::new(), FuturesUnordered::new(), None);
    loop {
        let (wake, mut exited) = (counts.next().filter(|at| exiting.is_none() || !counts.idle(*at)), None);
        tokio::select! {
            accepted = listener.accept() => connections.push(connected(accepted.map_err(|source| SessionError::Io { operation: Operation::Accept, source })?.0)),
            Some(()) = connections.next() => {}
            Some((label, reply)) = holds.recv() => {
                tracing::info!(%label, "held");
                counts = counts.held(&label);
                waiting.push((label, reply));
            }
            Some(labels) = closes.recv() => {
                let now = Instant::now().into_std();
                counts = labels.iter().fold(counts, |open, label| open.closed(label, now));
            }
            Some(label) = removals.next() => counts = counts.removed(&label, Instant::now().into_std()),
            Some(taken) = OptionFuture::from(exiting.as_mut()) => (exiting, exited) = (None, Some(taken?)),
            Some(()) = OptionFuture::from(wake.map(|at| time::sleep_until(Instant::from_std(at)))) => {}
        }
        let now = Instant::now().into_std();
        let due;
        (counts, due) = counts.due(now);
        removals.extend(due.into_iter().map(async |label| {
            match removed(docker, label.as_ref(), bound).await {
                Ok(()) => tracing::info!(%label, "removed its objects"),
                Err(failures) => NEVec::<DockerError>::iter(&failures).for_each(|failure| tracing::error!(%label, failure = %Report::new(failure), "could not remove an object")),
            }
            label
        }));
        waiting.extract_if(.., |(label, _)| !counts.removing(label)).for_each(|(_, reply)| match reply.send(()) {
            Ok(()) | Err(()) => (),
        });
        match (exited, counts.idle(now), exiting.is_none()) {
            (Some(taken), true, _) => {
                fs_err::tokio::remove_file(socket).await.map_err(DeploymentError::from)?;
                break Ok(taken);
            }
            (None, true, true) => exiting = Some(Box::pin(locked(guard.clone(), fs_err::File::lock))),
            (_, false, _) | (None, true, false) => (),
        }
    }
}
