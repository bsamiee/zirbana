//! `zirbana session serve` and `zirbana session attach`, the session process and the hold a test process keeps on it (decisions 242 to 249 and
//! 433 to 439).
//!
//! One `serve` per user and engine version listens on `session/<engine version>.sock` of the engine's folder, counts the connections holding
//! each session label, removes a label's containers, networks, and volumes 10 seconds after its last connection closes, and exits once it has
//! held no label and run no removal for a minute. A test process holds its runner's label through an `attach` child, which starts `serve`
//! where none answers and keeps its connection until its own input closes.

use core::error::Error;
use core::future;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::fs::TryLockError;
use std::os::unix::net;
use std::os::unix::process::parent_id;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::{env, io, thread};

use futures::future::OptionFuture;
use futures::stream::{self, FuturesUnordered, SelectAll};
use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id, Request, Response, ResponsePayload};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use sysexits::ExitCode;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::AsyncWriteExt as _;
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{self, Instant};
use tokio_util::codec::{Framed, FramedRead, FramedWrite, LinesCodec, LinesCodecError};
use zirbana_document::Scope;
use zirbana_drivers::docker::removal::removed;
use zirbana_drivers::docker::{Docker, DriverError, reached};
use zirbana_planner::access::endpoint;
use zirbana_planner::session::{Counts, label};
use zirbana_planner::supervisor::{Own, kept};
use zirbana_resolver::Os;

/// The longest line either side reads, one JSON-RPC message (decision 242).
const LIMIT: usize = 1 << 20;

/// The one method of the session process: a connection holds a label (`phase-05-plan.md` section 04.8 row 01).
const HOLD: &str = "hold";

/// `zirbana session`, each in the engine's folder of user scope (decision 205).
#[derive(Debug, clap::Subcommand)]
pub(crate) enum Session {
    /// Counts the connections holding each session label and removes a label's objects once its last closes, as `attach` starts it
    #[command(hide = true)]
    Serve(Home),
    /// Holds the session label of its caller's test runner until its own input closes, printing the answer to its hold
    Attach(Home),
}

/// The home whose `.zirbana` folder holds the socket, the lock, and the log, and the files `tend` reads.
#[derive(Debug, clap::Args)]
pub(crate) struct Home {
    #[arg(long, env = "HOME", hide = true)]
    pub(crate) home: PathBuf,
}

/// Parameters of `hold`.
#[derive(Debug, Serialize, Deserialize)]
struct Hold {
    label: String,
}

/// One connection's half the session process answers on, and each label it holds, once per `hold`.
#[derive(Debug)]
struct Peer {
    writer: FramedWrite<OwnedWriteHalf, LinesCodec>,
    labels: Vec<String>,
}

/// What the session process or a hold on it was doing when the system refused it.
#[derive(Debug, derive_more::Display)]
pub(crate) enum Step {
    #[display("start a session of its own")]
    Detach,
    #[display("start a runtime")]
    Runtime,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("start the session process")]
    Start,
    #[display("reach the session process at `{}`", _0.display())]
    Connect(PathBuf),
    #[display("write the session log")]
    Report,
    #[display("relay between the caller and the session process")]
    Relay,
}

/// Each way `serve` or `attach` fails, and through `sysexits::ExitCode` the status it exits with.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    #[error("could not {step}")]
    Io { step: Step, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("another session process holds `{}`", lock.display())]
    Held { lock: PathBuf },
    #[error("could not read the process table")]
    Processes(#[from] sysinfo::Error),
    #[error("the process table lists no process {pid} with a parent, the caller of `attach` or its test runner")]
    Unlisted { pid: u32 },
    #[error(transparent)]
    Docker(#[from] DriverError),
    #[error("could not write the hold as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("the session process sent a line past the limit or none")]
    Line(#[from] LinesCodecError),
    #[error("the session process answered with no JSON-RPC 2.0 response")]
    Unanswered(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("the session process refused the hold")]
    Refused(#[source] ErrorObjectOwned),
    #[error("the session process closed the connection")]
    Closed,
}

impl From<SessionError> for ExitCode {
    fn from(value: SessionError) -> Self {
        match value {
            SessionError::Io { step: _, source } | SessionError::File(source) => source.into(),
            SessionError::Held { lock: _ } => Self::TempFail,
            SessionError::Processes(_) | SessionError::Unlisted { pid: _ } => Self::OsErr,
            SessionError::Docker(_) => Self::Unavailable,
            SessionError::Encode(_) => Self::Software,
            SessionError::Line(_) | SessionError::Unanswered(_) | SessionError::Refused(_) | SessionError::Closed => Self::Protocol,
        }
    }
}

/// The engine's folder under a home, and the socket of this engine's version in it (decisions 205 and 242).
fn located(Home { home }: Home) -> (PathBuf, PathBuf) { (kept(Scope::User, &home, Own::Folder), kept(Scope::User, &home, Own::Session { version: env!("CARGO_PKG_VERSION") })) }

/// A runtime on this thread alone, since one task serves every connection and one relays a hold.
fn runtime() -> Result<Runtime, SessionError> { Builder::new_current_thread().enable_all().build().map_err(|source| SessionError::Io { step: Step::Runtime, source }) }

/// Starts a session of its own, takes the lock, listens where a killed process may have left its socket, and serves until idle (decisions 244
/// and 245).
pub(crate) fn serve(home: Home) -> Result<(), SessionError> {
    rustix::process::setsid().map_err(|errno| SessionError::Io { step: Step::Detach, source: errno.into() })?;
    let (folder, socket) = located(home);
    let lock = socket.with_extension("lock");
    fs_err::create_dir_all(folder.join("session"))?;
    let held = fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&lock)?;
    held.try_lock().map_err(|refused| match refused {
        TryLockError::WouldBlock => SessionError::Held { lock },
        TryLockError::Error(source) => SessionError::File(source),
    })?;
    match fs_err::remove_file(&socket) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => removal,
    }?;
    let listening = |source| SessionError::Io { step: Step::Listen(socket.clone()), source };
    let listener = net::UnixListener::bind(&socket).map_err(listening)?;
    listener.set_nonblocking(true).map_err(listening)?;
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let docker = reached(&endpoint(system, &folder)).map_err(DriverError::from)?;
    runtime()?.block_on(async { served(UnixListener::from_std(listener).map_err(listening)?, &docker).await })
}

/// Serves each connection on one task: a `hold` raises its label's count and is answered once no removal of that label runs, a closed
/// connection lowers the count of each label it held, each label that falls due is removed, and the process returns once idle (decisions 247,
/// 248, and 436 to 439).
async fn served(listener: UnixListener, docker: &Docker) -> Result<(), SessionError> {
    let report =
        async |failure: &dyn Error| tokio::io::stderr().write_all(format!("error: {}\n", Report::new(failure)).as_bytes()).await.map_err(|source| SessionError::Io { step: Step::Report, source });
    let answer = async |peer: &mut Peer, id: Id<'static>, asked: Result<String, ErrorObjectOwned>| match peer
        .writer
        .send(Response::new(asked.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string())
        .await
    {
        Ok(()) => Ok(()),
        Err(failure) => report(&failure).await,
    };
    // What a line asks as JSON-RPC 2.0 reads it, beside the id its answer carries: the label of a `hold`, or the error of its answer, the id
    // `null` where the line is no request (section 5).
    let asked = |line: &str| match serde_path_to_error::deserialize::<_, Request<'_>>(&mut serde_json::Deserializer::from_str(line)) {
        Ok(request) if request.method_name() == HOLD => (request.id().into_owned(), request.params().parse::<Hold>().map(|Hold { label }| label)),
        Ok(request) => (request.id().into_owned(), Err(ErrorCode::MethodNotFound.into())),
        Err(error) => match error.inner().classify() {
            Category::Data => (Id::Null, Err(ErrorCode::InvalidRequest.into())),
            Category::Io | Category::Syntax | Category::Eof => (Id::Null, Err(ErrorCode::ParseError.into())),
        },
    };
    let (mut counts, mut peers, mut waiting) = (Counts::new(Instant::now().into_std()), BTreeMap::new(), Vec::new());
    let (mut lines, mut removals, mut accepted) = (SelectAll::new(), FuturesUnordered::new(), 0_usize);
    loop {
        tokio::select! {
            connection = listener.accept() => {
                let (reader, writer) = connection.map_err(|source| SessionError::Io { step: Step::Accept, source })?.0.into_split();
                accepted += 1;
                let id = accepted;
                peers.insert(id, Peer { writer: FramedWrite::new(writer, LinesCodec::new_with_max_length(LIMIT)), labels: Vec::new() });
                lines.push(FramedRead::new(reader, LinesCodec::new_with_max_length(LIMIT)).map(move |line| (id, Some(line))).chain(stream::once(future::ready((id, None)))));
            }
            Some((id, line)) = lines.next() => match (line, peers.get_mut(&id)) {
                (Some(Ok(line)), Some(peer)) => match asked(&line) {
                    (request, Ok(label)) => {
                        counts = counts.held(&label);
                        peer.labels.push(label.clone());
                        if counts.removing(&label) {
                            waiting.push((id, request, label));
                        } else {
                            answer(peer, request, Ok(label)).await?;
                        }
                    }
                    (request, Err(refusal)) => answer(peer, request, Err(refusal)).await?,
                },
                (Some(Err(LinesCodecError::MaxLineLengthExceeded)), Some(peer)) => answer(peer, Id::Null, Err(ErrorCode::OversizedRequest.into())).await?,
                (Some(Err(failure)), _) => report(&failure).await?,
                (None, _) => {
                    let now = Instant::now().into_std();
                    counts = peers.remove(&id).into_iter().flat_map(|peer| peer.labels).fold(counts, |counts, label| counts.closed(&label, now));
                }
                (Some(Ok(_)), None) => {}
            },
            Some((label, outcome)) = removals.next() => {
                counts = counts.removed(String::as_str(&label), Instant::now().into_std());
                if let Err(failures) = outcome {
                    for failure in failures {
                        report(&failure).await?;
                    }
                }
                for (id, request, held) in waiting.extract_if(.., |(_, _, held)| *held == label) {
                    if let Some(peer) = peers.get_mut(&id) {
                        answer(peer, request, Ok(held)).await?;
                    }
                }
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
            break Ok(());
        }
    }
}

/// Holds the label of the caller's test runner on the session process, started where none answers, prints the answer to its hold, and keeps
/// its connection until its own input closes (decisions 243 to 246).
///
/// The caller is the process that started `attach`, and its test runner is that caller's parent.
pub(crate) fn attach(home: Home) -> Result<(), SessionError> {
    let (folder, socket) = located(home);
    let caller = Pid::from_u32(parent_id());
    let mut system = System::new()?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or(SessionError::Unlisted { pid: caller.as_u32() })?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).ok_or(SessionError::Unlisted { pid: runner.as_u32() })?;
    let absent = |error: &io::Error| matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused);
    let connected = match net::UnixStream::connect(&socket) {
        Err(error) if absent(&error) => {
            fs_err::create_dir_all(folder.join("logs"))?;
            let log = fs_err::OpenOptions::new().create(true).append(true).open(folder.join("logs/session.log"))?;
            env::current_exe()
                .and_then(|engine| Command::new(engine).args(["session", "serve"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(log.into_file()).spawn())
                .map_err(|source| SessionError::Io { step: Step::Start, source })?;
            let mut tries = 1..100;
            loop {
                match net::UnixStream::connect(&socket) {
                    Err(again) if absent(&again) && tries.next().is_some() => thread::sleep(Duration::from_millis(50)),
                    connected => break connected,
                }
            }
        }
        connected => connected,
    };
    let reaching = |source| SessionError::Io { step: Step::Connect(socket.clone()), source };
    let connected = connected.map_err(reaching)?;
    connected.set_nonblocking(true).map_err(reaching)?;
    let relaying = |source| SessionError::Io { step: Step::Relay, source };
    runtime()?.block_on(async {
        let mut framed = Framed::new(UnixStream::from_std(connected).map_err(reaching)?, LinesCodec::new_with_max_length(LIMIT));
        let params = serde_json::value::to_raw_value(&Hold { label: label(runner.as_u32(), start) })?;
        framed.send(serde_json::to_string(&Request::owned(HOLD.to_owned(), Some(params), Id::Number(0)))?).await?;
        let answer = framed.next().await.ok_or(SessionError::Closed)??;
        if let ResponsePayload::Error(refusal) = serde_path_to_error::deserialize::<_, Response<'_, String>>(&mut serde_json::Deserializer::from_str(&answer))?.payload {
            return Err(SessionError::Refused(refusal.into_owned()));
        }
        let mut stdout = tokio::io::stdout();
        stdout.write_all(format!("{answer}\n").as_bytes()).await.map_err(relaying)?;
        stdout.flush().await.map_err(relaying)?;
        let (mut input, mut sink) = (tokio::io::stdin(), tokio::io::sink());
        tokio::select! {
            copied = tokio::io::copy(&mut input, &mut sink) => copied.map(drop).map_err(relaying),
            Some(_) | None = framed.next() => Err(SessionError::Closed),
        }
    })
}
