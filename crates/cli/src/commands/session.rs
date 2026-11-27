use core::cell::{Cell, OnceCell, RefCell};
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::error::Report;
use std::fs::TryLockError;
use std::io::{self, ErrorKind};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use derive_more::FromStrError;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jiff::fmt::friendly::SpanParser;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload, TwoPointZero};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret as _;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use serde_with::de::DeserializeAsWrap;
use serde_with::{DisplayFromStr, serde_as};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::{Framed, LinesCodec, LinesCodecError};
use zirbana_catalog::Property;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::sweep::removed;
use zirbana_drivers::docker::{Docker, reached};
use zirbana_planner::docker::endpoint;
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::session::{Counts, label};
use zirbana_types::{ExternallyTagged, Scope, read};

use crate::error::{EngineError, Exchange, Fact, Operation};
use crate::host::{Home, SYSTEM, printed, processors, runtime, unread};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
enum Method {
    Hold,
    Fixture,
    Release,
}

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

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    handle: u64,
}

#[serde_as]
#[derive(Debug, Clone, Serialize)]
struct Fixed {
    handle: u64,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    values: BTreeMap<Property, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn waited(text: &str) -> Result<Duration, jiff::Error> { SpanParser::new().parse_unsigned_duration(text) }

fn located(home: &Path) -> PathBuf { kept(Scope::User, home, Own::Session { version: env!("CARGO_PKG_VERSION") }) }

fn codec() -> LinesCodec {
    const LIMIT: usize = 1 << 20;
    LinesCodec::new_with_max_length(LIMIT)
}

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

fn internal(error: &EngineError) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>) }

pub(crate) fn serve(Served { home: Home { home }, due, idle }: Served) -> Result<(), EngineError> {
    rustix::process::setsid().map_err(|errno| EngineError::Io { operation: Operation::Detach, source: errno.into() })?;
    let (socket, lock) = (located(&home), kept(Scope::User, &home, Own::SessionLock { version: env!("CARGO_PKG_VERSION") }));
    let reported = |payload: ResponsePayload<'_, &str>| printed("its start", format!("{}\n", Response::new(payload, Id::Null)).as_bytes());
    let failed = |error: EngineError| {
        if let Err(unwritten) = reported(ResponsePayload::error(internal(&error))) {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
        }
        error
    };
    let file = fs_err::create_dir_all(kept(Scope::User, &home, Own::In(Subfolder::Session)))
        .and_then(|()| fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&lock))
        .map_err(|source| failed(source.into()))?;
    file.try_lock().map_err(|refused| match refused {
        TryLockError::WouldBlock => EngineError::Locked { lock },
        TryLockError::Error(source) => failed(EngineError::Io { operation: Operation::Lock(lock), source }),
    })?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(failed)?);
    runtime.block_on(async {
        let listening: Result<_, EngineError> = try {
            let unbound = |source| EngineError::Io { operation: Operation::Listen(socket.clone()), source };
            match fs_err::tokio::remove_file(&socket).await {
                Err(absent) if absent.kind() == ErrorKind::NotFound => (),
                removal => removal.map_err(unbound)?,
            }
            let listener = UnixListener::bind(&socket).map_err(unbound)?;
            (listener, reached(&endpoint(SYSTEM, &home)).map_err(EngineError::from)?)
        };
        let (listener, docker) = listening.map_err(failed)?;
        reported(ResponsePayload::success("listening"))?;
        served(listener, &docker, &socket, bound, Counts::new(Instant::now().into_std(), due, idle)).await
    })
}

async fn served(listener: UnixListener, docker: &Docker, socket: &Path, bound: NonZero<usize>, mut counts: Counts) -> Result<(), EngineError> {
    let ((hold, mut holds), (close, mut closes)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let asked = |line: &str| -> (Id<'static>, Result<String, ErrorObjectOwned>) {
        let request = match requested(line) {
            Ok(request) => request,
            Err(refused) => return (Id::Null, Err(refused)),
        };
        let label = match request.method_name().parse::<Method>() {
            Ok(Method::Hold) => decoded::<Hold>(request.params.as_deref()).and_then(|Hold { label }| (!label.is_empty()).then_some(label).ok_or_else(|| ErrorCode::InvalidParams.into())),
            Ok(Method::Fixture | Method::Release) | Err(FromStrError { .. }) => Err(ErrorCode::MethodNotFound.into()),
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
            let answered = match outcome {
                Ok(label) => {
                    let (reply, replied) = oneshot::channel();
                    labels.push(label.clone());
                    match hold.send((label.clone(), reply)) {
                        Ok(()) | Err(SendError(_)) => (),
                    }
                    match replied.await {
                        Ok(()) => Ok(label),
                        Err(RecvError { .. }) => break,
                    }
                }
                Err(refused) => Err(refused),
            };
            if let Err(error) = lines.send(response(answered, id)).await {
                tracing::warn!(error = %Report::new(error), "could not answer a connection");
                break;
            }
        }
        match close.send(labels) {
            Ok(()) | Err(SendError(_)) => (),
        }
    };
    let (mut waiting, mut connections, mut removals) = (Vec::new(), FuturesUnordered::new(), FuturesUnordered::new());
    loop {
        tokio::select! {
            accepted = listener.accept() => connections.push(connected(accepted.map_err(|source| EngineError::Io { operation: Operation::Accept, source })?.0)),
            Some(()) = connections.next() => {}
            Some((label, reply)) = holds.recv() => {
                tracing::info!(label, "held");
                counts = counts.held(&label);
                waiting.push((label, reply));
            }
            Some(labels) = closes.recv() => {
                let now = Instant::now().into_std();
                counts = labels.iter().fold(counts, |open, label| open.closed(label, now));
            }
            Some(label) = removals.next() => counts = counts.removed(String::as_str(&label), Instant::now().into_std()),
            Some(()) = OptionFuture::from(counts.next().map(|at| time::sleep_until(Instant::from_std(at)))) => {}
        }
        let now = Instant::now().into_std();
        let due;
        (counts, due) = counts.due(now);
        removals.extend(due.into_iter().map(async |label| {
            match removed(docker, &label, bound).await {
                Ok(()) => tracing::info!(label, "removed its objects"),
                Err(failures) => NEVec::<DriverError>::iter(&failures).for_each(|failure| tracing::error!(label, failure = %Report::new(failure), "could not remove an object")),
            }
            label
        }));
        waiting.extract_if(.., |(label, _)| !counts.removing(label)).for_each(|(_, reply)| match reply.send(()) {
            Ok(()) | Err(()) => (),
        });
        if counts.idle(now) {
            fs_err::tokio::remove_file(socket).await?;
            break Ok(());
        }
    }
}

pub(crate) async fn held(home: &Path, label: &str) -> Result<(Framed<UnixStream, LinesCodec>, String), EngineError> {
    let socket = located(home);
    let parsed = for<'line> |line: &'line str, exchange: Exchange| -> Result<Response<'line, String>, EngineError> { read(line.as_bytes()).map_err(|source| EngineError::Decode { exchange, source }) };
    let reached = async || {
        let (deadline, starting) = (Instant::now() + Duration::from_secs(5), |source| EngineError::Io { operation: Operation::Start("the session process"), source });
        loop {
            match UnixStream::connect(&socket).await {
                Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) && Instant::now() < deadline => (),
                connected => break connected.map_err(|source| EngineError::Io { operation: Operation::Connect(socket.clone()), source }),
            }
            fs_err::tokio::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Logs))).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(kept(Scope::User, home, Own::SessionLog)).await?.into_std().await.into_file();
            let mut serve =
                Command::new(env::current_exe().map_err(starting)?).args(["session", "serve", "--home"]).arg(home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(log).spawn().map_err(starting)?;
            let (mut line, output) = (String::new(), serve.stdout.take().ok_or_else(|| starting(ErrorKind::BrokenPipe.into()))?);
            let bytes = time::timeout_at(deadline, BufReader::new(output).read_line(&mut line)).await.map_err(|elapsed| starting(elapsed.into()))?.map_err(starting)?;
            if bytes == 0 {
                serve.wait().await.map_err(starting)?;
            } else if let ResponsePayload::Error(answer) = parsed(&line, Exchange::Start)?.payload {
                serve.wait().await.map_err(starting)?;
                return Err(EngineError::Unserved { exchange: Exchange::Start, answer: answer.into_owned() });
            }
        }
    };
    let hold = async || {
        let mut framed = Framed::new(reached().await?, codec());
        let params = serde_json::value::to_raw_value(&Hold { label: label.to_owned() })?;
        let answer = match framed.send(serde_json::to_string(&Request::borrowed(&Method::Hold.to_string(), Some(&params), Id::Number(0)))?).await {
            Ok(()) => framed.next().await.transpose(),
            Err(error) => Err(error),
        };
        let answer = match answer {
            Ok(Some(answer)) => answer,
            Ok(None) => return Ok(None),
            Err(LinesCodecError::Io(error)) if matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match parsed(&answer, Exchange::Hold)? {
            Response { jsonrpc: Some(TwoPointZero), payload: ResponsePayload::Success(answered), id: Id::Number(0), extensions: _ } if *answered == label => Ok(Some((framed, answer))),
            Response { jsonrpc: _, payload: ResponsePayload::Error(answer), id: _, extensions: _ } => Err(EngineError::Unserved { exchange: Exchange::Hold, answer: answer.into_owned() }),
            Response { jsonrpc: _, payload: ResponsePayload::Success(_), id: _, extensions: _ } => Err(EngineError::Unheld { label: label.to_owned() }),
        }
    };
    match hold().await? {
        Some(first) => Ok(first),
        None => hold().await?.ok_or(EngineError::Closed),
    }
}

pub(crate) fn attach(home: &Path) -> Result<(), EngineError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| EngineError::System { fact: Fact::Process(pid.as_u32()), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).filter(|start| *start > 0).ok_or_else(|| unlisted(runner, None))?;
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned());
    let relaying = |source| EngineError::Io { operation: Operation::Relay, source };
    let relayed = |sent: Result<(), LinesCodecError>| match sent {
        Ok(()) => Ok(()),
        Err(LinesCodecError::Io(source)) => unread(Err(source)).map_err(relaying),
        Err(refused @ LinesCodecError::MaxLineLengthExceeded) => Err(EngineError::Line(refused)),
    };
    let runtime = runtime()?;
    let outcome = runtime.block_on(async {
        let (mut session, hold) = held(home, &mine).await?;
        let docker = reached(&endpoint(SYSTEM, home))?;
        let mut lines = Framed::new(tokio::io::join(tokio::io::stdin(), tokio::io::stdout()), codec());
        relayed(lines.send(hold).await)?;
        let (fixtures, next, root) = (RefCell::new(BTreeMap::new()), Cell::new(1), OnceCell::new());
        let fixed = async |params: Option<&RawValue>| -> Result<Fixed, ErrorObjectOwned> {
            let asked = decoded::<fixture::Asked>(params)?;
            let request = decoded::<DeserializeAsWrap<zirbana_document::Request, ExternallyTagged<zirbana_document::Request>>>(Some(&*asked.request))?.into_inner();
            let handle = next.replace(next.get() + 1);
            let (taken, values) = Box::pin(fixture::started(&docker, home, &mine, handle, &root, &asked, &request)).await.map_err(|error| internal(&error))?;
            fixtures.borrow_mut().insert(handle, taken);
            let values = values.iter().map(|(property, value)| (*property, value.expose_secret().to_owned())).collect();
            Ok(Fixed { handle, values })
        };
        let released = async |params: Option<&RawValue>| -> Result<(), ErrorObjectOwned> {
            let Release { handle } = decoded(params)?;
            let kept = fixtures.borrow_mut().remove(&handle).ok_or_else(|| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some("handle")))?;
            Box::pin(fixture::released(&docker, kept)).await.map_err(|error| internal(&error))
        };
        let answered = async |line: String| -> String {
            let request = match requested(&line) {
                Ok(request) => request,
                Err(refused) => return response::<()>(Err(refused), Id::Null),
            };
            let (id, params) = (request.id().into_owned(), request.params.as_deref());
            match request.method_name().parse::<Method>() {
                Ok(Method::Fixture) => response(fixed(params).await, id),
                Ok(Method::Release) => response(released(params).await, id),
                Ok(Method::Hold) | Err(FromStrError { .. }) => response::<()>(Err(ErrorCode::MethodNotFound.into()), id),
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
                Some(_) | None = session.next() => return Err(EngineError::Closed),
            }
        }
        Ok(())
    });
    runtime.shutdown_background();
    outcome
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod fixture;
