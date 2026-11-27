use core::cell::{Cell, RefCell};
use core::num::NonZero;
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
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::sweep::removed;
use zirbana_drivers::docker::{Docker, reached};
use zirbana_planner::docker::endpoint;
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::session::{Counts, label};
use zirbana_types::{ExternallyTagged, Scope, read};

use crate::{EngineError, Home, Operation, SYSTEM, processors, runtime};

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
    Serve(Home),
    #[command(about = "Holds the session label of its caller's test runner until its own input closes, printing the answer to its \
        hold", long_about = None)]
    Attach(Home),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    label: String,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    #[serde_as(deserialize_as = "ExternallyTagged<zirbana_document::Request>")]
    request: zirbana_document::Request,
    instance: fixture::Instance,
}

#[derive(Debug, Deserialize)]
struct Formed {
    request: Box<RawValue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    handle: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn located(home: &Path) -> PathBuf { kept(Scope::User, home, Own::Session { version: env!("CARGO_PKG_VERSION") }) }

fn codec() -> LinesCodec {
    const LIMIT: usize = 1 << 20;
    LinesCodec::new_with_max_length(LIMIT)
}

pub(crate) fn serve(home: &Path) -> Result<(), EngineError> {
    rustix::process::setsid().map_err(|errno| EngineError::Io { operation: Operation::Detach, source: errno.into() })?;
    let (socket, lock) = (located(home), kept(Scope::User, home, Own::SessionLock { version: env!("CARGO_PKG_VERSION") }));
    let reported = |payload: ResponsePayload<'_, &str>| {
        let mut stdout = io::stdout().lock();
        crate::unread(writeln!(stdout, "{}", Response::new(payload, Id::Null)).and_then(|()| stdout.flush())).map_err(|source| EngineError::Io { operation: Operation::Print("its start"), source })
    };
    let failed = |error: EngineError| match reported(ResponsePayload::error(ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(&error).to_string(), None::<()>))) {
        Ok(()) => error,
        Err(unwritten) => {
            tracing::warn!(error = %Report::new(unwritten), "could not report the failure of its start");
            error
        }
    };
    let held = fs_err::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Session)))
        .and_then(|()| fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&lock))
        .map_err(|source| failed(source.into()))?;
    held.try_lock().map_err(|refused| match refused {
        TryLockError::WouldBlock => EngineError::Locked { lock },
        TryLockError::Error(source) => failed(EngineError::Io { operation: Operation::Lock(lock.clone()), source }),
    })?;
    let (runtime, bound) = (runtime().map_err(failed)?, processors().map_err(failed)?);
    let listening: Result<_, EngineError> = try {
        match fs_err::remove_file(&socket) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            removal => removal,
        }
        .map_err(EngineError::File)?;
        {
            let _entered = runtime.enter();
            UnixListener::bind(&socket)
        }
        .map_err(|source| EngineError::Io { operation: Operation::Listen(socket.clone()), source })?
    };
    let listener = listening.map_err(failed)?;
    let docker = reached(&endpoint(SYSTEM, home)).map_err(|source| failed(source.into()))?;
    reported(ResponsePayload::success("listening"))?;
    runtime.block_on(served(listener, &docker, &socket, bound))
}

async fn served(listener: UnixListener, docker: &Docker, socket: &Path, bound: NonZero<usize>) -> Result<(), EngineError> {
    let answer = |reply: oneshot::Sender<()>| match reply.send(()) {
        Ok(()) | Err(()) => (),
    };
    let ((hold, mut holds), (close, mut closes)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let asked = |line: &str| match read::<Request<'_>>(line.as_bytes()).map_err(serde_path_to_error::Error::into_inner).map(|request| (request.method_name().parse::<Method>(), request)) {
        Ok((Ok(Method::Hold), request)) => (
            request.id().into_owned(),
            read::<Hold>(request.params.as_deref().map_or("null", RawValue::get).as_bytes())
                .map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
                .and_then(|Hold { label }| (!label.is_empty()).then_some(label).ok_or_else(|| ErrorCode::InvalidParams.into())),
        ),
        Ok((Ok(Method::Fixture | Method::Release) | Err(FromStrError { .. }), request)) => (request.id().into_owned(), Err(ErrorCode::MethodNotFound.into())),
        Err(error) => match error.classify() {
            Category::Data => (Id::Null, Err(ErrorObjectOwned::from(ErrorCode::InvalidRequest))),
            Category::Io | Category::Syntax | Category::Eof => (Id::Null, Err(ErrorCode::ParseError.into())),
        },
    };
    let connected = async |connection: UnixStream| {
        let (mut lines, mut labels) = (Framed::new(connection, codec()), Vec::new());
        loop {
            let line = lines.next().await;
            if matches!(line, Some(Err(LinesCodecError::MaxLineLengthExceeded | LinesCodecError::Io(_)))) {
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
                    match hold.send((label.clone(), reply)) {
                        Ok(()) | Err(SendError(_)) => (),
                    }
                    match replied.await {
                        Ok(()) => Ok(label),
                        Err(RecvError { .. }) => break,
                    }
                }
                Err(refusal) => Err(refusal),
            };
            if let Err(error) = lines.send(Response::new(answered.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()).await {
                tracing::warn!(error = %Report::new(error), "could not answer a connection");
                break;
            }
        }
        match close.send(labels) {
            Ok(()) | Err(SendError(_)) => (),
        }
    };
    let (mut counts, mut waiting, mut connections, mut removals) = (Counts::new(Instant::now().into_std()), Vec::new(), FuturesUnordered::new(), FuturesUnordered::new());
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
        waiting.extract_if(.., |(label, _)| !counts.removing(label)).for_each(|(_, reply)| answer(reply));
        if counts.idle(now) {
            fs_err::tokio::remove_file(socket).await?;
            break Ok(());
        }
    }
}

pub(crate) async fn held(home: &Path, label: &str) -> Result<(Framed<UnixStream, LinesCodec>, String), EngineError> {
    let socket = located(home);
    let reaching = |source| EngineError::Io { operation: Operation::Connect(socket.clone()), source };
    let decoded =
        for<'line> |line: &'line str, operation: Operation| -> Result<Response<'line, String>, EngineError> { read(line.as_bytes()).map_err(|source| EngineError::Decode { operation, source }) };
    let reached = async || {
        let (deadline, starting) = (Instant::now() + Duration::from_secs(5), |source| EngineError::Io { operation: Operation::Start("the session process"), source });
        loop {
            match UnixStream::connect(&socket).await {
                Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) && Instant::now() < deadline => (),
                connected => break connected.map_err(reaching),
            }
            fs_err::tokio::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Logs))).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(kept(Scope::User, home, Own::SessionLog)).await?.into_std().await.into_file();
            let mut serve =
                Command::new(env::current_exe().map_err(starting)?).args(["session", "serve", "--home"]).arg(home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(log).spawn().map_err(starting)?;
            let (mut line, output) = (String::new(), serve.stdout.take().ok_or_else(|| starting(ErrorKind::BrokenPipe.into()))?);
            let read = time::timeout_at(deadline, BufReader::new(output).read_line(&mut line)).await.map_err(|elapsed| starting(elapsed.into()))?.map_err(starting)?;
            if read == 0 {
                serve.wait().await.map_err(starting)?;
                time::sleep(Duration::from_millis(50)).await;
            } else if let ResponsePayload::Error(answer) = decoded(&line, Operation::Start("the session process"))?.payload {
                serve.wait().await.map_err(starting)?;
                return Err(EngineError::Unserved { operation: Operation::Start("its listener"), answer: answer.into_owned() });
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

pub(crate) fn attach(home: &Path) -> Result<(), EngineError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| EngineError::System { operation: Operation::Process(pid.as_u32()), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).filter(|start| *start > 0).ok_or_else(|| unlisted(runner, None))?;
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned());
    let relaying = |source| EngineError::Io { operation: Operation::Relay, source };
    let runtime = runtime()?;
    let outcome = runtime.block_on(async {
        let (mut framed, hold) = held(home, &mine).await?;
        let docker = reached(&endpoint(SYSTEM, home))?;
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
                Ok(Method::Hold) | Err(FromStrError { .. }) => Err(ErrorCode::MethodNotFound.into()),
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
    runtime.shutdown_background();
    outcome
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod fixture;
