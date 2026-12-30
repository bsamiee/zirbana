use core::fmt;
use core::mem::DropGuard;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use jsonrpsee_types::{Response, ResponsePayload, TwoPointZero};
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;
use tokio::sync::{SetOnce, oneshot};

use crate::FixtureError;
use crate::protocol::{Action, Answer, Detail, FailureClass, Isolation, Message, Request, Subject, Values};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENGINE]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Engine {
    pub executable: PathBuf,
    pub directory: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
}

impl Default for Engine {
    fn default() -> Self { Self { executable: "zirbana".into(), directory: ".".into(), environment: BTreeMap::new() } }
}

impl Engine {
    pub(crate) async fn acquire(&self, subject: Subject, instance: Isolation) -> Result<(Lease, Values), FixtureError> {
        Session::of(self)?.call(Request::Acquire { subject, instance }, Reply::Lease).await
    }
}

// --- [CALLS]

enum Reply {
    Lease(oneshot::Sender<Result<(Lease, Values), FixtureError>>),
    Done(oneshot::Sender<Result<(), FixtureError>>),
}

impl Reply {
    fn settle(self, session: &Arc<Session>, answer: Result<&RawValue, FixtureError>) {
        match self {
            Self::Lease(caller) => drop(caller.send(answer.and_then(|answer| session.lease(answer)))),
            Self::Done(caller) => drop(caller.send(answer.map(|_| ()))),
        }
    }
}

// --- [LEASES]

#[derive(Debug, Clone)]
pub(crate) struct Handle {
    session: Arc<Session>,
    number: u64,
}

impl Handle {
    pub(crate) fn perform(&self, action: Action) -> impl Future<Output = Result<(), FixtureError>> + Send + use<> { self.session.call(Request::Perform { handle: self.number, action }, Reply::Done) }

    fn release(&self) -> impl Future<Output = Result<(), FixtureError>> + Send + use<> { self.session.call(Request::Release { handle: self.number }, Reply::Done) }
}

#[derive(Debug)]
pub(crate) struct Lease(DropGuard<Handle, fn(Handle)>);

impl Lease {
    fn new(handle: Handle) -> Self { Self(DropGuard::new(handle, |handle| drop(handle.release()))) }

    pub(crate) fn handle(&self) -> &Handle { &self.0 }

    pub(crate) async fn release(self) -> Result<(), FixtureError> { DropGuard::dismiss(self.0).release().await }
}

// --- [SESSIONS]

struct Connection {
    requests: PipeWriter,
    calls: BTreeMap<u64, Reply>,
    last: u64,
}

impl Connection {
    fn send(&mut self, request: Request, reply: Reply) {
        self.last += 1;
        self.calls.insert(self.last, reply);
        let message = json!(Message { jsonrpc: TwoPointZero, id: self.last, request });
        drop(self.requests.write_all(format!("{message}\n").as_bytes()));
    }
}

#[derive(Debug)]
enum End {
    Exited(Option<ExitStatus>),
    Unreadable(String),
}

impl From<&End> for FixtureError {
    fn from(end: &End) -> Self {
        match end {
            End::Exited(status) => Self::Ended { status: *status },
            End::Unreadable(line) => Self::Unreadable { line: line.clone() },
        }
    }
}

struct Session {
    connection: Mutex<Option<Connection>>,
    end: SetOnce<End>,
}

impl fmt::Debug for Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Session").field("end", &self.end.get()).finish_non_exhaustive() }
}

impl Session {
    fn of(engine: &Engine) -> Result<Arc<Self>, FixtureError> {
        let mut sessions = lock(&SESSIONS);
        match sessions.get(engine).filter(|session| session.connection().is_some()) {
            Some(open) => Ok(Arc::clone(open)),
            None => {
                let started = Self::start(engine).map_err(|source| FixtureError::Start { executable: engine.executable.clone(), source })?;
                sessions.insert(engine.clone(), Arc::clone(&started));
                Ok(started)
            }
        }
    }

    fn start(Engine { executable, directory, environment }: &Engine) -> io::Result<Arc<Self>> {
        let ((stdin, requests), (answers, stdout), (errors, stderr)) = (io::pipe()?, io::pipe()?, io::pipe()?);
        let engine = Command::new(executable).args(["internal", "hold"]).current_dir(directory).envs(environment).stdin(stdin).stdout(stdout).stderr(stderr).spawn()?;
        let connection = Connection { requests, calls: BTreeMap::new(), last: 0 };
        let session = Arc::new(Self { connection: Mutex::new(Some(connection)), end: SetOnce::new() });
        let serving = Arc::clone(&session);
        thread::spawn(move || serving.serve(engine, answers, errors));
        Ok(session)
    }

    fn connection(&self) -> MutexGuard<'_, Option<Connection>> { lock(&self.connection) }

    // --- [REQUESTS]

    fn call<T: Send>(self: &Arc<Self>, request: Request, reply: fn(oneshot::Sender<Result<T, FixtureError>>) -> Reply) -> impl Future<Output = Result<T, FixtureError>> + Send + use<T> {
        let (session, (caller, answer)) = (Arc::clone(self), oneshot::channel());
        match self.connection().as_mut() {
            Some(connection) => connection.send(request, reply(caller)),
            None => drop(caller),
        }
        async move {
            match answer.await {
                Ok(answer) => answer,
                Err(_) => Err(session.end.wait().await.into()),
            }
        }
    }

    fn lease(self: &Arc<Self>, answer: &RawValue) -> Result<(Lease, Values), FixtureError> {
        let Answer { handle: number, values } = read(answer.get()).map_err(|_| FixtureError::Unreadable { line: answer.get().to_owned() })?;
        Ok((Lease::new(Handle { session: Arc::clone(self), number }), values))
    }

    // --- [ANSWERS]

    fn serve(self: &Arc<Self>, mut engine: Child, answers: PipeReader, mut errors: PipeReader) {
        let end = thread::scope(|scope| {
            scope.spawn(|| io::copy(&mut errors, &mut io::stderr()));
            let unreadable = BufReader::new(answers).lines().map_while(Result::ok).find(|line| self.answer(line).is_none());
            drop(self.connection().take());
            match unreadable {
                Some(line) => {
                    drop(engine.kill().and_then(|()| engine.wait()));
                    End::Unreadable(line)
                }
                None => End::Exited(engine.wait().ok()),
            }
        });
        drop(self.end.set(end));
    }

    fn answer(self: &Arc<Self>, line: &str) -> Option<()> {
        let Response { id, payload, .. } = read::<Response<'_, &RawValue>>(line).ok()?;
        let number = id.try_parse_inner_as_number().ok()?;
        let reply = self.connection().as_mut()?.calls.remove(&number)?;
        let answer = match payload {
            ResponsePayload::Success(answer) => Ok(*answer),
            ResponsePayload::Error(error) => {
                let message = error.message().to_owned();
                Err(match error.data().and_then(|data| read(data.get()).ok()) {
                    Some(Detail::Field(field)) => FixtureError::Invalid { field, message },
                    Some(Detail::Failure { class }) => FixtureError::Refused { class, message },
                    None => FixtureError::Refused { class: FailureClass::Defect, message },
                })
            }
        };
        reply.settle(self, answer);
        Some(())
    }
}

// --- [VALUES] --------------------------------------------------------------------------

static SESSIONS: Mutex<BTreeMap<Engine, Arc<Session>>> = Mutex::new(BTreeMap::new());

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> { shared.lock().unwrap_or_else(PoisonError::into_inner) }

fn read<'json, T: Deserialize<'json>>(json: &'json str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(json)) }
