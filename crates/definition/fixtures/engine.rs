use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Lines, PipeReader, PipeWriter, Write};
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;

use jsonrpsee_types::{Response, ResponsePayload, TwoPointZero};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::json;
use serde_json::value::RawValue;
use tokio::sync::oneshot;

use crate::FixtureError;
use crate::protocol::{Action, Answer, Detail, FailureClass, Isolation, Message, Request, Subject, Values};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENGINE]

#[derive(Debug, Clone, PartialEq, Eq)]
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
        let process = Process::start(self).map_err(|source| FixtureError::Start { executable: self.executable.clone(), source })?;
        let process = Arc::new(Mutex::new(process));
        let Answer { handle, values } = call(&process, Request::Acquire { subject, instance }).await?;
        Ok((Lease { process, handle }, values))
    }
}

// --- [LEASES]

#[derive(Debug, Clone)]
pub(crate) struct Lease {
    process: Arc<Mutex<Process>>,
    handle: u64,
}

impl Lease {
    pub(crate) async fn perform(&self, action: Action) -> Result<(), FixtureError> { call(&self.process, Request::Perform { handle: self.handle, action }).await.map(|IgnoredAny| ()) }

    pub(crate) async fn release(self) -> Result<(), FixtureError> { call(&self.process, Request::Release { handle: self.handle }).await.map(|IgnoredAny| ()) }
}

// --- [PROCESSES]

#[derive(Debug)]
struct Process {
    pipes: Option<(PipeWriter, Lines<BufReader<PipeReader>>)>,
    unreadable: Option<String>,
    status: Arc<OnceLock<Option<ExitStatus>>>,
}

impl Process {
    fn start(Engine { executable, directory, environment }: &Engine) -> io::Result<Self> {
        static INHERITABLE_PIPES: Mutex<()> = Mutex::new(());
        let _starting = INHERITABLE_PIPES.lock().unwrap_or_else(PoisonError::into_inner);
        let ((stdin, requests), (answers, stdout), (mut errors, stderr)) = (io::pipe()?, io::pipe()?, io::pipe()?);
        let mut engine = Command::new(executable).args(["internal", "hold"]).current_dir(directory).envs(environment).stdin(stdin).stdout(stdout).stderr(stderr).spawn()?;
        let status = Arc::new(OnceLock::new());
        let ended = Arc::clone(&status);
        thread::spawn(move || {
            drop(io::copy(&mut errors, &mut io::stderr()));
            _ = ended.set(engine.wait().ok());
        });
        Ok(Self { pipes: Some((requests, BufReader::new(answers).lines())), unreadable: None, status })
    }

    fn call<T: DeserializeOwned>(&mut self, request: Request) -> Result<T, FixtureError> {
        let message = json!(Message { jsonrpc: TwoPointZero, id: 1, request });
        let line = self.pipes.as_mut().and_then(|(requests, answers)| {
            requests.write_all(format!("{message}\n").as_bytes()).ok()?;
            answers.next()?.ok()
        });
        line.as_deref().and_then(decode).unwrap_or_else(|| {
            self.pipes = None;
            self.unreadable = self.unreadable.take().or(line);
            Err(match &self.unreadable {
                Some(line) => FixtureError::Unreadable { line: line.clone() },
                None => FixtureError::Ended { status: *self.status.wait() },
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn call<T: DeserializeOwned + Send + 'static>(process: &Arc<Mutex<Process>>, request: Request) -> Result<T, FixtureError> {
    let (process, (caller, answer)) = (Arc::clone(process), oneshot::channel());
    thread::spawn(move || drop(caller.send(process.lock().unwrap_or_else(PoisonError::into_inner).call(request))));
    answer.await.unwrap_or(Err(FixtureError::Ended { status: None }))
}

fn decode<T: DeserializeOwned>(line: &str) -> Option<Result<T, FixtureError>> {
    match read::<Response<'_, &RawValue>>(line)?.payload {
        ResponsePayload::Success(answer) => read(answer.get()).map(Ok),
        ResponsePayload::Error(error) => {
            let message = error.message().to_owned();
            Some(Err(match error.data().and_then(|data| read(data.get())) {
                Some(Detail::Field(field)) => FixtureError::Invalid { field, message },
                Some(Detail::Failure { class }) => FixtureError::Refused { class, message },
                None => FixtureError::Refused { class: FailureClass::Defect, message },
            }))
        }
    }
}

fn read<'json, T: Deserialize<'json>>(json: &'json str) -> Option<T> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(json)).ok() }
