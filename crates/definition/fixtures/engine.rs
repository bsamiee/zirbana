use core::{fmt, iter};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;

use jsonrpsee_types::{Response, ResponsePayload, TwoPointZero};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::value::RawValue;
use tokio::sync::oneshot;

use crate::protocol::{Action, Answer, Detail, Isolation, Message, Operation, Part, Request, Subject, Values};
use crate::{FailureClass, FixtureError};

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
    pub(crate) async fn acquire(&self, subject: Subject, instance: Isolation) -> Result<Lease, FixtureError> {
        let unstarted = |source: io::Error| FixtureError::new(FailureClass::Refused, format_args!("could not start `{}`: {source}", self.executable.display()));
        let app = if let Subject::App(name) = subject { Some(name) } else { None };
        let calls = self.start().map_err(unstarted)?;
        let Answer { handle, values } = call(&calls, Request::Acquire { subject, instance }).await?;
        Ok(Lease { calls, handle, app, values: Arc::new(values) })
    }

    fn start(&self) -> io::Result<mpsc::Sender<Call>> {
        static INHERITABLE_PIPES: Mutex<()> = Mutex::new(());
        let Self { executable, directory, environment } = self;
        let _starting = INHERITABLE_PIPES.lock().unwrap_or_else(PoisonError::into_inner);
        let ((stdin, requests), (answers, stdout), (mut errors, stderr)) = (io::pipe()?, io::pipe()?, io::pipe()?);
        let mut engine = Command::new(executable).args(["internal", "hold"]).current_dir(directory).envs(environment).stdin(stdin).stdout(stdout).stderr(stderr).spawn()?;
        let ending = thread::spawn(move || {
            drop(io::copy(&mut errors, &mut io::stderr()));
            engine.wait().ok()
        });
        let (calls, called) = mpsc::channel::<Call>();
        thread::spawn(move || {
            let Some((call, line)) = exchange(requests, answers, &called) else { return };
            let failure = line.map_or_else(|| ended(ending.join().ok().flatten()), |line| unreadable(&line));
            iter::once(call).chain(called).for_each(|call| drop(call.reply.send(Err(failure.clone()))));
        });
        Ok(calls)
    }
}

// --- [LEASES]

#[derive(Clone)]
#[expect(unnameable_types, reason = "closes `Selection`, as restricting a trait needs nightly Rust")]
pub struct Lease {
    calls: mpsc::Sender<Call>,
    handle: u64,
    pub(crate) app: Option<&'static str>,
    pub(crate) values: Arc<Values>,
}

impl fmt::Debug for Lease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_set().entries(self.values.resources.keys().chain(self.values.processes.keys())).finish() }
}

impl Lease {
    pub(crate) async fn perform(&self, part: Part, operation: Operation) -> Result<(), FixtureError> {
        call(&self.calls, Request::Perform { handle: self.handle, action: Action { part, operation } }).await.map(|IgnoredAny| ())
    }

    pub(crate) async fn release(self) -> Result<(), FixtureError> { call(&self.calls, Request::Release { handle: self.handle }).await.map(|IgnoredAny| ()) }
}

struct Call {
    line: String,
    reply: oneshot::Sender<Result<Box<RawValue>, FixtureError>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn call<T: DeserializeOwned>(calls: &mpsc::Sender<Call>, request: Request) -> Result<T, FixtureError> {
    let (reply, answer) = oneshot::channel();
    let message = serde_json::to_string(&Message { jsonrpc: TwoPointZero, id: 1, request }).map_err(|error| FixtureError::new(FailureClass::Refused, error))?;
    drop(calls.send(Call { line: format!("{message}\n"), reply }));
    let answer = answer.await.unwrap_or_else(|_| Err(ended(None)))?;
    read(answer.get()).ok_or_else(|| unreadable(answer.get()))
}

fn exchange(mut requests: PipeWriter, answers: PipeReader, calls: &mpsc::Receiver<Call>) -> Option<(Call, Option<String>)> {
    let mut answers = BufReader::new(answers).lines();
    calls.iter().find_map(|call| {
        let line = requests.write_all(call.line.as_bytes()).ok().and_then(|()| answers.next()?.ok());
        match line.as_deref().and_then(decode) {
            Some(answer) => {
                drop(call.reply.send(answer));
                None
            }
            None => Some((call, line)),
        }
    })
}

// --- [ANSWERS]

fn decode(line: &str) -> Option<Result<Box<RawValue>, FixtureError>> {
    Some(match read::<Response<'_, &RawValue>>(line)?.payload {
        ResponsePayload::Success(answer) => Ok((**answer).to_owned()),
        ResponsePayload::Error(error) => Err(match error.data().and_then(|data| read(data.get())) {
            Some(Detail::Field(field)) => FixtureError::new(FailureClass::Refused, format_args!("{} ({field})", error.message())),
            Some(Detail::Failure { class }) => FixtureError::new(class, error.message()),
            None => FixtureError::new(FailureClass::Defect, error.message()),
        }),
    })
}

fn read<'json, T: Deserialize<'json>>(json: &'json str) -> Option<T> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(json)).ok() }

fn unreadable(line: &str) -> FixtureError { FixtureError::new(FailureClass::Defect, format_args!("the engine wrote a line that this version of the crate cannot read: {line}")) }

fn ended(status: Option<ExitStatus>) -> FixtureError {
    let status = status.map_or_else(String::new, |status| format!(" with {status}"));
    FixtureError::new(FailureClass::Unavailable, format_args!("the engine ended{status}. It wrote the cause to standard error"))
}
