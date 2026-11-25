//! `zirbana session serve` and `zirbana session attach`, the session process and the hold a test process keeps on it (decisions 242 to 249 and
//! 433 to 439).
//!
//! One `serve` per user and engine version listens on `session/<engine version>.sock` of the engine's folder, counts the connections holding
//! each session label, removes a label's containers, networks, and volumes 10 seconds after its last connection closes, and exits once it has
//! held no label and run no removal for a minute, its socket file removed first. A test process holds its runner's label through an `attach`
//! child, which starts `serve` where none answers, reads the one line `serve` writes once it listens or fails, and keeps its connection until
//! its own input closes.

use core::cell::{Cell, RefCell};
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::error::Report;
use std::fs::TryLockError;
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use derive_more::FromStrError;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload, TwoPointZero};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret as _;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use serde_with::serde_as;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::mpsc::error::SendError;
use tokio::sync::oneshot::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::codec::{Framed, LinesCodec, LinesCodecError};
use zirbana_document::Scope;
use zirbana_drivers::docker::removal::removed;
use zirbana_drivers::docker::{Docker, DriverError, reached};
use zirbana_planner::access::endpoint;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::session::{Counts, label};
use zirbana_types::{ExternallyTagged, read};

use crate::{EngineError, Home, Operation, SYSTEM, runtime};

/// The one method of the session process: a connection holds a label (decision 423).
const HOLD: &str = "hold";

mod fixture;

/// `zirbana session`, each in the engine's folder of user scope (decision 205).
#[derive(Debug, clap::Subcommand)]
pub(crate) enum Session {
    /// Counts the connections holding each session label and removes a label's objects once its last closes, as `attach` starts it
    #[command(hide = true)]
    Serve(Home),
    /// Holds the session label of its caller's test runner until its own input closes, printing the answer to its hold
    Attach(Home),
}

/// Parameters of `hold`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    label: String,
}

/// The methods `attach` answers on its standard streams (decision 475).
#[derive(Debug, Clone, Copy, derive_more::FromStr)]
#[from_str(rename_all = "lowercase")]
enum Method {
    Fixture,
    Release,
}

/// Parameters of `fixture`: a request in its document form, and the server it runs on (decision 475).
#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    #[serde_as(deserialize_as = "ExternallyTagged<zirbana_document::Request>")]
    request: zirbana_document::Request,
    instance: fixture::Instance,
}

/// The request of `fixture` as its caller wrote it.
#[derive(Debug, Deserialize)]
struct Formed {
    request: Box<RawValue>,
}

/// Parameters of `release`: the handle a `fixture` answered with.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    handle: u64,
}

/// What a connection tells the task that owns the counts: a hold of a label, answered once no removal of that label runs, and its close, with
/// each label it held.
#[derive(Debug)]
enum Told {
    Hold(String, oneshot::Sender<()>),
    Closed(Vec<String>),
}

/// The engine's folder under a home, and the socket of this engine's version in it (decisions 205 and 242).
fn located(home: &Path) -> (PathBuf, PathBuf) { (kept(Scope::User, home, Own::Folder), kept(Scope::User, home, Own::Session { version: env!("CARGO_PKG_VERSION") })) }

/// A line codec of one JSON-RPC message under the limit either side reads (decision 242).
fn codec() -> LinesCodec {
    const LIMIT: usize = 1 << 20;
    LinesCodec::new_with_max_length(LIMIT)
}

/// Starts a session of its own, takes the lock, listens where a killed process may have left its socket, writes one JSON-RPC line on stdout,
/// `listening` once it listens or the error that stopped it, and serves until idle (decisions 244 and 245).
///
/// A second `serve` that fails the lock writes no line and exits, since the first listens, and `attach` reads the end of its output as that.
pub(crate) fn serve(home: &Path) -> Result<(), EngineError> {
    rustix::process::setsid().map_err(|errno| EngineError::Io { operation: Operation::Detach, source: errno.into() })?;
    let (folder, socket) = located(home);
    let lock = socket.with_extension("lock");
    let reported = |payload: ResponsePayload<'_, &str>| {
        let mut stdout = io::stdout().lock();
        crate::unread(writeln!(stdout, "{}", Response::new(payload, Id::Null)).and_then(|()| stdout.flush())).map_err(|source| EngineError::Io { operation: Operation::Print("its start"), source })
    };
    // A failure before the process listens is the one line `attach` reads, beside the `error:` line of its log.
    let failed = |error: EngineError| match reported(ResponsePayload::error(ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(&error).to_string(), None::<()>))) {
        Ok(()) => error,
        Err(unwritten) => {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
            error
        }
    };
    let held = fs_err::create_dir_all(folder.join("session")).and_then(|()| fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&lock)).map_err(|source| failed(source.into()))?;
    held.try_lock().map_err(|refused| match refused {
        TryLockError::WouldBlock => EngineError::Locked { lock },
        TryLockError::Error(source) => failed(EngineError::Io { operation: Operation::Lock(concat!("session/", env!("CARGO_PKG_VERSION"), ".lock")), source }),
    })?;
    let runtime = runtime().map_err(failed)?;
    let listening: Result<_, EngineError> = try {
        match fs_err::remove_file(&socket) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            removal => removal,
        }
        .map_err(EngineError::File)?;
        let listener = {
            let _entered = runtime.enter();
            UnixListener::bind(&socket)
        }
        .map_err(|source| EngineError::Io { operation: Operation::Listen(socket.clone()), source })?;
        (listener, reached(&endpoint(SYSTEM, &folder)).map_err(|source| EngineError::from(DriverError::from(source)))?)
    };
    let (listener, docker) = listening.map_err(failed)?;
    reported(ResponsePayload::success("listening"))?;
    runtime.block_on(served(listener, &docker, &socket))
}

/// Serves each connection beside the counts this task owns: a `hold` raises its label's count and is answered once no removal of that label runs,
/// a closed connection lowers the count of each label it held, each label that falls due is removed, and the process removes its socket file and
/// returns once idle, so a later `attach` starts a process of its own (decisions 247, 248, and 436 to 439).
///
/// Each connection answers its lines in order as JSON-RPC 2.0, a `hold` once this task answers it, and tells its close with each label it held. A
/// line past the limit or no UTF-8 is answered with its error and ends that line alone, its frame rebuilt from its parts, since the codec ends its
/// read once at a refused line and reads its socket before the lines it holds, and a failed read or write ends the connection (decisions 242 and
/// 437).
async fn served(listener: UnixListener, docker: &Docker, socket: &Path) -> Result<(), EngineError> {
    // A connection that closed before its answer needs none.
    let answer = |reply: oneshot::Sender<()>| match reply.send(()) {
        Ok(()) | Err(()) => (),
    };
    let (tell, mut told) = mpsc::unbounded_channel();
    // What a line asks beside the id its answer carries: the label of a `hold`, a label of no character refused, or the error of its answer, the
    // id `null` where the line is no request, text after the request among them (section 5).
    let asked = |line: &str| match read::<Request<'_>>(line.as_bytes()).map_err(serde_path_to_error::Error::into_inner) {
        // The params are one object, never a list in its place, as decision 423 states them, and no params read as `null`, which no object is.
        Ok(request) if request.method_name() == HOLD => (
            request.id().into_owned(),
            read::<Hold>(request.params.as_deref().map_or("null", RawValue::get).as_bytes())
                .map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
                .and_then(|Hold { label }| (!label.is_empty()).then_some(label).ok_or_else(|| ErrorCode::InvalidParams.into())),
        ),
        Ok(request) => (request.id().into_owned(), Err(ErrorCode::MethodNotFound.into())),
        Err(error) => match error.classify() {
            Category::Data => (Id::Null, Err(ErrorObjectOwned::from(ErrorCode::InvalidRequest))),
            Category::Io | Category::Syntax | Category::Eof => (Id::Null, Err(ErrorCode::ParseError.into())),
        },
    };
    let connected = async |connection: UnixStream| {
        let (mut lines, mut labels) = (Framed::new(connection, codec()), Vec::new());
        loop {
            let line = lines.next().await;
            if matches!(line, Some(Err(_))) {
                lines = Framed::from_parts(lines.into_parts());
            }
            let (id, asked) = match line {
                None => break,
                Some(Ok(line)) => asked(&line),
                Some(Err(LinesCodecError::MaxLineLengthExceeded)) => (Id::Null, Err(ErrorCode::OversizedRequest.into())),
                Some(Err(LinesCodecError::Io(error))) if error.kind() == ErrorKind::InvalidData => (Id::Null, Err(ErrorCode::ParseError.into())),
                Some(Err(LinesCodecError::Io(error))) => {
                    tracing::warn!(error = %Report::new(error), "could not read a connection");
                    break;
                }
            };
            let answered = match asked {
                Ok(label) => {
                    let (reply, replied) = oneshot::channel();
                    labels.push(label.clone());
                    match (tell.send(Told::Hold(label.clone(), reply)), replied.await) {
                        (Ok(()), Ok(())) => Ok(label),
                        // The task that owns the counts ended, and the process with it.
                        (Err(SendError(_)), _) | (_, Err(RecvError { .. })) => break,
                    }
                }
                Err(refusal) => Err(refusal),
            };
            if let Err(error) = lines.send(Response::new(answered.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()).await {
                tracing::warn!(error = %Report::new(error), "could not answer a connection");
                break;
            }
        }
        match tell.send(Told::Closed(labels)) {
            Ok(()) | Err(SendError(_)) => (),
        }
    };
    let (mut counts, mut waiting, mut connections, mut removals) = (Counts::new(Instant::now().into_std()), Vec::new(), FuturesUnordered::new(), FuturesUnordered::new());
    loop {
        tokio::select! {
            accepted = listener.accept() => connections.push(connected(accepted.map_err(|source| EngineError::Io { operation: Operation::Accept, source })?.0)),
            Some(()) = connections.next() => {}
            Some(heard) = told.recv() => match heard {
                Told::Hold(label, reply) => {
                    counts = counts.held(&label);
                    tracing::info!(label, "held");
                    if counts.removing(&label) {
                        waiting.push((label, reply));
                    } else {
                        answer(reply);
                    }
                }
                Told::Closed(labels) => {
                    let now = Instant::now().into_std();
                    counts = labels.iter().fold(counts, |counts, label| counts.closed(label, now));
                }
            },
            Some((label, outcome)) = removals.next() => {
                counts = counts.removed(String::as_str(&label), Instant::now().into_std());
                match outcome {
                    Ok(()) => tracing::info!(label, "removed its objects"),
                    Err(failures) => NEVec::<DriverError>::iter(&failures).for_each(|failure| tracing::error!(label, failure = %Report::new(failure), "could not remove an object")),
                }
                waiting.extract_if(.., |(held, _)| *held == label).for_each(|(_, reply)| answer(reply));
            }
            Some(()) = OptionFuture::from(counts.next().map(|at| time::sleep_until(Instant::from_std(at)))) => {}
        }
        let now = Instant::now().into_std();
        let due;
        (counts, due) = counts.due(now);
        removals.extend(due.into_iter().map(async |label| {
            let outcome = removed(docker, &label).await;
            (label, outcome)
        }));
        if counts.idle(now) {
            fs_err::tokio::remove_file(socket).await?;
            break Ok(());
        }
    }
}

/// The connection that holds `label` on the session process of `home`, started where none answers, and the answer to its hold (decisions 243 to
/// 245, 361, and 362).
///
/// The session process at its socket, or one started here once its one line says it listens, all within the 5 seconds of decision 245: a start
/// that writes no line lost the lock to another, which listens soon or frees it as it ends idle, so the socket is tried again. A connection the
/// session process closes before its answer, as one ending idle does, takes one more try, which finds its socket file gone and starts a process of
/// its own.
pub(crate) async fn held(home: &Path, label: &str) -> Result<(Framed<UnixStream, LinesCodec>, String), EngineError> {
    let (folder, socket) = located(home);
    let reaching = |source| EngineError::Io { operation: Operation::Connect(socket.clone()), source };
    // One JSON-RPC 2.0 response the session process wrote, text after it refused, its failure naming what was read.
    let decoded =
        for<'line> |line: &'line str, operation: Operation| -> Result<Response<'line, String>, EngineError> { read(line.as_bytes()).map_err(|source| EngineError::Decode { operation, source }) };
    let reached = async || {
        let (deadline, starting) = (Instant::now() + Duration::from_secs(5), |source| EngineError::Io { operation: Operation::Start("the session process"), source });
        loop {
            match UnixStream::connect(&socket).await {
                Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) && Instant::now() < deadline => (),
                connected => break connected.map_err(reaching),
            }
            fs_err::tokio::create_dir_all(folder.join("logs")).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(folder.join("logs/session.log")).await?.into_std().await.into_file();
            let mut serve =
                Command::new(env::current_exe().map_err(starting)?).args(["session", "serve", "--home"]).arg(home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(log).spawn().map_err(starting)?;
            let (mut line, output) = (String::new(), serve.stdout.take().ok_or_else(|| starting(ErrorKind::BrokenPipe.into()))?);
            let read = time::timeout_at(deadline, BufReader::new(output).read_line(&mut line)).await.map_err(|elapsed| starting(elapsed.into()))?.map_err(starting)?;
            if read == 0 {
                serve.wait().await.map_err(starting)?;
                time::sleep(Duration::from_millis(50)).await;
            } else if let ResponsePayload::Error(answer) = decoded(&line, Operation::Start("the session process"))?.payload {
                // A process that reported its failure ends at once, and is waited for, so none outlives the command that started it.
                serve.wait().await.map_err(starting)?;
                return Err(EngineError::Unserved { operation: Operation::Start("its listener"), answer: answer.into_owned() });
            }
        }
    };
    let hold = async || {
        let mut framed = Framed::new(reached().await?, codec());
        let params = serde_json::value::to_raw_value(&Hold { label: label.to_owned() })?;
        // A connection closed before its answer, at the write or the read, is none.
        let answer = match framed.send(serde_json::to_string(&Request::borrowed(HOLD, Some(&params), Id::Number(0)))?).await {
            Ok(()) => framed.next().await.transpose(),
            Err(error) => Err(error),
        };
        let answer = match answer {
            Ok(Some(answer)) => answer,
            Ok(None) => return Ok(None),
            Err(LinesCodecError::Io(error)) if matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match decoded(&answer, Operation::Answer)? {
            Response { jsonrpc: Some(TwoPointZero), payload: ResponsePayload::Success(answered), id: Id::Number(0), extensions: _ } if *answered == label => Ok(Some((framed, answer))),
            Response { jsonrpc: _, payload: ResponsePayload::Error(answer), id: _, extensions: _ } => Err(EngineError::Unserved { operation: Operation::Hold, answer: answer.into_owned() }),
            Response { jsonrpc: _, payload: ResponsePayload::Success(_), id: _, extensions: _ } => Err(EngineError::Unheld { label: label.to_owned() }),
        }
    };
    match hold().await? {
        Some(first) => Ok(first),
        None => hold().await?.ok_or(EngineError::Closed),
    }
}

/// Holds the label of the caller's test runner on the session process, started where none answers, prints the answer to its hold, and answers
/// each line of its input as JSON-RPC 2.0 until that input closes (decisions 243 to 246, 475, and 534).
///
/// The caller is the process that started `attach`, its test runner is that caller's parent, and the label joins `attach`'s own process group,
/// which separates each run a shell under job control starts. `fixture` takes `{ request, instance }`, the request in its document form, and is
/// answered by a handle and the fixture's values by property, and `release` takes that handle at its scope's end; lines are answered as each
/// ends, every one before `attach` ends once its input closes, and a fixture never released stays until the session process removes its label.
pub(crate) fn attach(home: &Path) -> Result<(), EngineError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| EngineError::System { operation: Operation::Process(pid.as_u32()), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    // `sysinfo` reads a start of 0 for a process macOS keeps from it, which names no start.
    let start = system.process(runner).map(Process::start_time).filter(|start| *start > 0).ok_or_else(|| unlisted(runner, None))?;
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned());
    let relaying = |source| EngineError::Io { operation: Operation::Relay, source };
    let runtime = runtime()?;
    let outcome = runtime.block_on(async {
        let (mut framed, hold) = held(home, &mine).await?;
        let docker = reached(&endpoint(SYSTEM, &located(home).0)).map_err(|source| EngineError::from(DriverError::from(source)))?;
        let mut stdout = tokio::io::stdout();
        let mut written = async |line: String| {
            crate::unread(try {
                stdout.write_all(format!("{line}\n").as_bytes()).await?;
                stdout.flush().await?
            })
        };
        written(hold).await.map_err(relaying)?;
        let (fixtures, next) = (RefCell::new(BTreeMap::new()), Cell::new(1));
        let invalid =
            |refused: serde_path_to_error::Error<serde_json::Error>| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string()));
        let failed = |error: EngineError| ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(&error).to_string(), None::<()>);
        // A fixture's handle and values by property, the request's document form naming its template beside its structure's files (decision 363).
        let fixed = async |params: &str| -> Result<Value, ErrorObjectOwned> {
            let (Fixture { request, instance }, Formed { request: form }) =
                read::<Fixture>(params.as_bytes()).and_then(|fixture| Ok((fixture, read::<Formed>(params.as_bytes())?))).map_err(invalid)?;
            let handle = next.replace(next.get() + 1);
            let (taken, values) = Box::pin(fixture::started(&docker, home, &mine, handle, &request, form.get(), instance)).await.map_err(failed)?;
            fixtures.borrow_mut().insert(handle, taken);
            let values = values.iter().map(|(property, value)| (property.to_string(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>();
            Ok(json!({ "handle": handle, "values": values }))
        };
        let released = async |params: &str| -> Result<Value, ErrorObjectOwned> {
            let Release { handle } = read::<Release>(params.as_bytes()).map_err(invalid)?;
            let kept = fixtures.borrow_mut().remove(&handle).ok_or_else(|| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some("handle")))?;
            Box::pin(fixture::released(&docker, kept)).await.map(|()| Value::Null).map_err(failed)
        };
        // One line's answer by its id: `null` where the line is no request, as `serve` answers its own.
        let answered = async |line: Result<String, ErrorCode>| -> String {
            let request = match line.and_then(|line| {
                read::<Request<'_>>(line.as_bytes())
                    .map(|request| (request.id().into_owned(), request.method_name().to_owned(), request.params.as_deref().map_or("null", RawValue::get).to_owned()))
                    .map_err(|error| match error.into_inner().classify() {
                        Category::Data => ErrorCode::InvalidRequest,
                        Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError,
                    })
            }) {
                Ok(request) => request,
                Err(code) => return Response::new(ResponsePayload::<Value>::error(ErrorObjectOwned::from(code)), Id::Null).to_string(),
            };
            let (id, method, params) = request;
            let outcome = match method.parse::<Method>() {
                Ok(Method::Fixture) => fixed(&params).await,
                Ok(Method::Release) => released(&params).await,
                Err(FromStrError { .. }) => Err(ErrorCode::MethodNotFound.into()),
            };
            Response::new(outcome.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()
        };
        let (mut lines, mut answers, mut open) = (BufReader::new(tokio::io::stdin()).lines(), FuturesUnordered::new(), true);
        while open || !answers.is_empty() {
            tokio::select! {
                line = lines.next_line(), if open => match line {
                    Ok(None) => open = false,
                    Ok(Some(line)) => answers.push(answered(Ok(line))),
                    Err(error) if error.kind() == ErrorKind::InvalidData => answers.push(answered(Err(ErrorCode::ParseError))),
                    Err(error) => return Err(relaying(error)),
                },
                Some(answer) = answers.next() => written(answer).await.map_err(relaying)?,
                Some(_) | None = framed.next() => return Err(EngineError::Closed),
            }
        }
        Ok(())
    });
    // A read of stdin runs on a blocking thread no drop of a runtime ends while the caller's input stays open, so the runtime leaves it behind.
    runtime.shutdown_background();
    outcome
}
