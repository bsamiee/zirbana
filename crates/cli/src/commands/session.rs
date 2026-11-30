use core::cell::{Cell, OnceCell, RefCell};
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::unix::process::parent_id;
use std::path::Path;

use derive_more::FromStrError;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jiff::fmt::friendly::SpanParser;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload};
use nonempty_collections::NEVec;
use rustix::process::{Resource, Rlimit};
use secrecy::ExposeSecret as _;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::{Framed, LinesCodecError};
use zirbana_deployment::{DeploymentError, Exchange, Fact, Operation, Printed, VERSION, codec, held, locked, printed, processors, release_fixture, start_fixture, tried, unread};
use zirbana_docker::{Docker, DockerError, endpoint, local, removed};
use zirbana_document::{AttachMethod, FixtureParams, FixtureResult, HoldParams, Label, ReleaseParams, SYSTEM, ServeMethod, read};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_planner::session::{Counts, label};

use crate::host::{Home, runtime};

// --- [CONSTANTS] -----------------------------------------------------------------------

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, clap::Subcommand)]
#[command(about = "`zirbana session`, each in the engine's folder of user scope", long_about = None)]
pub(crate) enum Session {
    #[command(about = "Counts the connections holding each session label and removes a label's objects once its last closes, as `attach` starts \
        it", long_about = None)]
    #[command(hide = true)]
    Serve(Served),
    #[command(about = "Holds the session label of its caller's test runner until its own input closes, printing the answer to its \
        hold", long_about = None)]
    Attach(Home),
}

#[derive(Debug, clap::Args)]
#[command(about = "The home of the session process and its two waits, Ryuk's unless stated", long_about = None)]
pub(crate) struct Served {
    #[command(flatten)]
    home: Home,
    #[arg(help = "How long after its last connection closes a label's objects are removed", long_help = None)]
    #[arg(long, hide = true, default_value = "10s", value_parser = waited)]
    due: Duration,
    #[arg(help = "How long the process runs holding no label and running no removal before it exits", long_help = None)]
    #[arg(long, hide = true, default_value = "1m", value_parser = waited)]
    idle: Duration,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn waited(text: &str) -> Result<Duration, jiff::Error> { SpanParser::new().parse_unsigned_duration(text) }

fn refusal(error: LinesCodecError) -> Result<ErrorCode, io::Error> {
    match error {
        LinesCodecError::MaxLineLengthExceeded => Ok(ErrorCode::OversizedRequest),
        LinesCodecError::Io(source) if source.kind() == ErrorKind::InvalidData => Ok(ErrorCode::ParseError),
        LinesCodecError::Io(source) => Err(source),
    }
}

fn requested(line: &str) -> Result<Request<'_>, ErrorObjectOwned> {
    read(line.as_bytes()).map_err(|refused| match refused.into_inner().classify() {
        Category::Data => ErrorCode::InvalidRequest.into(),
        Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError.into(),
    })
}

fn decoded<'params, T>(params: Option<&'params RawValue>) -> Result<T, ErrorObjectOwned>
where T: Deserialize<'params> {
    read(params.map_or("null", RawValue::get).as_bytes()).map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
}

fn response<T>(outcome: Result<T, ErrorObjectOwned>, id: Id<'_>) -> String
where T: Serialize + Clone {
    Response::new(outcome.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()
}

fn internal(error: &DeploymentError) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>) }

pub(crate) fn serve(Served { home: Home { home }, due, idle }: Served) -> Result<(), DeploymentError> {
    rustix::process::setsid().map_err(|errno| DeploymentError::Io { operation: Operation::Detach, source: errno.into() })?;
    let (socket, lock) = (kept(EngineHome::User(&home), Own::Socket { version: VERSION }), kept(EngineHome::User(&home), Own::SessionLock { version: VERSION }));
    let reported = |payload: ResponsePayload<'_, &str>| printed(Printed::Start, format!("{}\n", Response::new(payload, Id::Null)).as_bytes());
    let failed = |error: DeploymentError| {
        if let Err(unwritten) = reported(ResponsePayload::error(internal(&error))) {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
        }
        error
    };
    let files = rustix::process::getrlimit(Resource::Nofile);
    let raised = rustix::process::setrlimit(Resource::Nofile, Rlimit { current: files.maximum, ..files });
    raised.map_err(|errno| failed(DeploymentError::Io { operation: Operation::Files, source: errno.into() }))?;
    let held = tried(&lock, fs_err::File::try_lock).map_err(failed)?.ok_or_else(|| failed(DeploymentError::Locked { lock }))?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(failed)?);
    let _exiting = runtime.block_on(async {
        let listening: Result<_, DeploymentError> = try {
            let reached = local(SYSTEM, EngineHome::User(&home)).await.map_err(DeploymentError::from)?;
            let docker = reached.ok_or_else(|| DeploymentError::from(DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(&home)) }))?;
            let unbound = |source| DeploymentError::Io { operation: Operation::Listen(socket.clone()), source };
            match fs_err::tokio::remove_file(&socket).await {
                Err(absent) if absent.kind() == ErrorKind::NotFound => (),
                removal => removal.map_err(unbound)?,
            }
            (UnixListener::bind(&socket).map_err(unbound)?, docker)
        };
        let (listener, docker) = listening.map_err(failed)?;
        reported(ResponsePayload::success("listening"))?;
        served(listener, &docker, &home, &socket, bound, Counts::new(Instant::now().into_std(), due, idle)).await
    })?;
    drop(held);
    Ok(())
}

async fn served(listener: UnixListener, docker: &Docker, home: &Path, socket: &Path, bound: NonZero<usize>, mut counts: Counts) -> Result<fs_err::File, DeploymentError> {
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
            accepted = listener.accept() => connections.push(connected(accepted.map_err(|source| DeploymentError::Io { operation: Operation::Accept, source })?.0)),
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
                fs_err::tokio::remove_file(socket).await?;
                break Ok(taken);
            }
            (None, true, true) => exiting = Some(Box::pin(locked(guard.clone(), fs_err::File::lock))),
            (_, false, _) | (None, true, false) => (),
        }
    }
}

pub(crate) fn attach(home: &Path) -> Result<(), DeploymentError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| DeploymentError::System { fact: Fact::Process(pid.as_u32()), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).filter(|start| *start > 0).ok_or_else(|| unlisted(runner, None))?;
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned());
    let relaying = |source| DeploymentError::Io { operation: Operation::Relay, source };
    let relayed = |sent: Result<(), LinesCodecError>| match sent {
        Ok(()) => Ok(()),
        Err(LinesCodecError::Io(source)) => unread(Err(source)).map_err(relaying),
        Err(refused @ LinesCodecError::MaxLineLengthExceeded) => Err(DeploymentError::Line(refused)),
    };
    let (runtime, bound) = (runtime()?, processors()?);
    let outcome = runtime.block_on(async {
        let (mut session, hold) = held(home, &mine).await?;
        let docker = local(SYSTEM, EngineHome::User(home)).await?.ok_or_else(|| DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(home)) })?;
        let mut lines = Framed::new(tokio::io::join(tokio::io::stdin(), tokio::io::stdout()), codec());
        relayed(lines.send(hold).await)?;
        let (fixtures, next, root) = (RefCell::new(BTreeMap::new()), Cell::new(1), OnceCell::new());
        let fixed = async |params: Option<&RawValue>| -> Result<FixtureResult, ErrorObjectOwned> {
            let asked = decoded::<FixtureParams>(params)?;
            let handle = next.replace(next.get() + 1);
            let (taken, values) = Box::pin(start_fixture(&docker, home, &mine, handle, &root, &asked, bound)).await.map_err(|error| internal(&error))?;
            fixtures.borrow_mut().insert(handle, taken);
            let values = values.iter().map(|(property, value)| (*property, value.expose_secret().to_owned())).collect();
            Ok(FixtureResult { handle, values })
        };
        let released = async |params: Option<&RawValue>| -> Result<(), ErrorObjectOwned> {
            let ReleaseParams { handle } = decoded(params)?;
            let kept = fixtures.borrow_mut().remove(&handle).ok_or_else(|| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some("handle")))?;
            Box::pin(release_fixture(&docker, kept)).await.map_err(|error| internal(&error))
        };
        let answered = async |line: String| -> String {
            let request = match requested(&line) {
                Ok(request) => request,
                Err(refused) => return response::<()>(Err(refused), Id::Null),
            };
            let (id, params) = (request.id().into_owned(), request.params.as_deref());
            match request.method_name().parse::<AttachMethod>() {
                Ok(AttachMethod::Fixture) => response(fixed(params).await, id),
                Ok(AttachMethod::Release) => response(released(params).await, id),
                Err(FromStrError { .. }) => response::<()>(Err(ErrorCode::MethodNotFound.into()), id),
            }
        };
        let (mut answers, mut open) = (FuturesUnordered::new(), true);
        while open || !answers.is_empty() {
            tokio::select! {
                line = lines.next(), if open => match line.map(|read| read.map_err(refusal)) {
                    None => open = false,
                    Some(Ok(line)) => answers.push(answered(line)),
                    Some(Err(Ok(code))) => {
                        lines = Framed::from_parts(lines.into_parts());
                        relayed(lines.send(response::<()>(Err(code.into()), Id::Null)).await)?;
                    }
                    Some(Err(Err(error))) => return Err(relaying(error)),
                },
                Some(written) = answers.next() => relayed(lines.send(written).await)?,
                Some(_) | None = session.next() => return Err(DeploymentError::Closed { exchange: Exchange::Hold }),
            }
        }
        Ok(())
    });
    runtime.shutdown_background();
    outcome
}
