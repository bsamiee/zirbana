use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::Path;

use derive_more::FromStrError;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload};
use nonempty_collections::NEVec;
use rustix::process::{Resource, Rlimit};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::{Framed, LinesCodecError};
use zirbana_deployment::{DeploymentError, Printed, VERSION, codec, locked, printed, processors, tried};
use zirbana_docker::{Docker, DockerError, endpoint, local, removed};
use zirbana_document::{HoldParams, Label, SYSTEM, ServeMethod, read};
use zirbana_plan::{EngineHome, Own, kept};

use crate::labels::Counts;
use crate::{Operation, SessionError, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refusal(error: LinesCodecError) -> Result<ErrorCode, io::Error> {
    match error {
        LinesCodecError::MaxLineLengthExceeded => Ok(ErrorCode::OversizedRequest),
        LinesCodecError::Io(source) if source.kind() == ErrorKind::InvalidData => Ok(ErrorCode::ParseError),
        LinesCodecError::Io(source) => Err(source),
    }
}

pub(crate) fn requested(line: &str) -> Result<Request<'_>, ErrorObjectOwned> {
    read(line.as_bytes()).map_err(|refused| match refused.into_inner().classify() {
        Category::Data => ErrorCode::InvalidRequest.into(),
        Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError.into(),
    })
}

pub(crate) fn decoded<'params, T>(params: Option<&'params RawValue>) -> Result<T, ErrorObjectOwned>
where T: Deserialize<'params> {
    read(params.map_or("null", RawValue::get).as_bytes()).map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
}

pub(crate) fn response<T>(outcome: Result<T, ErrorObjectOwned>, id: Id<'_>) -> String
where T: Serialize + Clone {
    Response::new(outcome.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()
}

pub(crate) fn internal(error: &(impl core::error::Error + ?Sized)) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>) }

pub fn serve(home: &Path, due: Duration, idle: Duration) -> Result<(), SessionError> {
    rustix::process::setsid().map_err(|errno| SessionError::Io { operation: Operation::Detach, source: errno.into() })?;
    let (socket, lock) = (kept(EngineHome::User(home), Own::Socket { version: VERSION }), kept(EngineHome::User(home), Own::SessionLock { version: VERSION }));
    let reported = |payload: ResponsePayload<'_, &str>| printed(Printed::Start, format!("{}\n", Response::new(payload, Id::Null)).as_bytes());
    let failed = |error: SessionError| {
        if let Err(unwritten) = reported(ResponsePayload::error(internal(&error))) {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
        }
        error
    };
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
        let request = match requested(line) {
            Ok(request) => request,
            Err(refused) => return (Id::Null, Err(refused)),
        };
        let label = match request.method_name().parse::<ServeMethod>() {
            Ok(ServeMethod::Hold) => decoded::<HoldParams>(request.params.as_deref()).map(|HoldParams { label }| label),
            Err(FromStrError { .. }) => Err(ErrorCode::MethodNotFound.into()),
        };
        (request.id().into_owned(), label)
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
            let (reply, replied) = oneshot::channel();
            let sent = outcome.as_ref().map(|label| {
                labels.push(label.clone());
                hold.send((label.clone(), reply))
            });
            let waited = match sent {
                Ok(Ok(()) | Err(SendError(_))) => replied.await,
                Err(ErrorObject { .. }) => Ok(()),
            };
            if let Err(RecvError { .. }) = waited {
                break;
            }
            if let Err(error) = lines.send(response(outcome, id)).await {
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
