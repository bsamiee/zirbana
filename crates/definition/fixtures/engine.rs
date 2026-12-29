use core::iter;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::thread;

use jsonrpsee_types::{Response, ResponsePayload};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};

use crate::{FixtureError, FixtureValues};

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
    pub(crate) async fn acquire(&self, request: Value) -> Result<Acquired, FixtureError> {
        let session = self.session().await?;
        let owner = session.clone();
        let acquired = session.call("acquire", request, |answer| {
            let Answer { handle, values: AnswerValues { connections, variables } } = read(answer.get())?;
            Ok(Acquired { lease: Lease { session: owner, handle, released: None }, values: connections, variables })
        });
        acquired.await
    }

    async fn session(&self) -> Result<Session, FixtureError> {
        let mut sessions = SESSIONS.lock().await;
        match sessions.entry(self.clone()) {
            Entry::Occupied(open) => Ok(open.get().clone()),
            Entry::Vacant(vacant) => {
                let session = Session::open(self).map_err(|source| FixtureError::Start { executable: self.executable.clone(), source })?;
                Ok(vacant.insert(session).clone())
            }
        }
    }
}

// --- [LEASE]

#[derive(Deserialize)]
struct Answer {
    handle: u64,
    values: AnswerValues,
}

#[derive(Deserialize)]
struct AnswerValues {
    #[serde(flatten)]
    connections: FixtureValues,
    variables: BTreeMap<String, String>,
}

pub(crate) struct Acquired {
    pub(crate) lease: Lease,
    pub(crate) values: FixtureValues,
    pub(crate) variables: BTreeMap<String, String>,
}

#[derive(Debug)]
pub(crate) struct Lease {
    session: Session,
    handle: u64,
    released: Option<oneshot::Sender<Result<(), FixtureError>>>,
}

impl Lease {
    pub(crate) async fn perform(&self, action: Value) -> Result<(), FixtureError> { self.session.call("perform", json!({ "handle": self.handle, "action": action }), |_| Ok(())).await }

    pub(crate) async fn release(mut self) -> Result<(), FixtureError> {
        let (sender, receiver) = oneshot::channel();
        self.released = Some(sender);
        drop(self);
        receiver.await?
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let released = self.released.take();
        self.session.send("release", json!({ "handle": self.handle }), |answer| drop(released.map(|sender| sender.send(answer.map(|_| ())))));
    }
}

// --- [SESSION]

struct Call {
    method: &'static str,
    params: Value,
    settle: Box<dyn FnOnce(Result<&RawValue, FixtureError>) + Send>,
}

#[derive(Debug, Clone)]
struct Session(Sender<Call>);

impl Session {
    fn open(engine: &Engine) -> io::Result<Self> {
        let ((requests, mut input), (output, replies), (mut errors, reports)) = (io::pipe()?, io::pipe()?, io::pipe()?);
        let mut child = Command::new(&engine.executable).args(["internal", "hold"]).current_dir(&engine.directory).envs(&engine.environment).stdin(requests).stdout(replies).stderr(reports).spawn()?;
        let ((calls, called), (asked, asking)) = (mpsc::channel::<Call>(), mpsc::channel());
        thread::spawn(move || {
            iter::zip(1_u64.., called).for_each(|(id, call)| {
                let request = json!({ "jsonrpc": "2.0", "id": id, "method": call.method, "params": call.params });
                drop(asked.send((id, call)));
                drop(input.write_all(format!("{request}\n").as_bytes()));
            });
        });
        let (engine, forwarding) = (engine.clone(), thread::spawn(move || io::copy(&mut errors, &mut io::stderr())));
        thread::spawn(move || {
            let mut pending = BTreeMap::new();
            let answered = BufReader::new(output).lines().map_while(Result::ok).try_for_each(|line| {
                pending.extend(asking.try_iter());
                settle(&mut pending, &line).ok_or(line)
            });
            SESSIONS.blocking_lock().remove(&engine);
            drop(answered.is_err().then(|| child.kill()));
            let status = child.wait().ok();
            drop(forwarding.join());
            pending.into_values().chain(asking.into_iter().map(|(_, call)| call)).for_each(|call| {
                let line = answered.as_ref().err().cloned();
                (call.settle)(Err(line.map_or(FixtureError::Ended { status }, |line| FixtureError::Unreadable { line })));
            });
        });
        Ok(Self(calls))
    }

    async fn call<T: Send + 'static>(&self, method: &'static str, params: Value, decode: impl FnOnce(&RawValue) -> Result<T, FixtureError> + Send + 'static) -> Result<T, FixtureError> {
        let (sender, receiver) = oneshot::channel();
        self.send(method, params, move |answer| drop(sender.send(answer.and_then(decode))));
        receiver.await?
    }

    fn send(&self, method: &'static str, params: Value, settle: impl FnOnce(Result<&RawValue, FixtureError>) + Send + 'static) { drop(self.0.send(Call { method, params, settle: Box::new(settle) })); }
}

// --- [VALUES] --------------------------------------------------------------------------

static SESSIONS: Mutex<BTreeMap<Engine, Session>> = Mutex::const_new(BTreeMap::new());

// --- [OPERATIONS] ----------------------------------------------------------------------

fn settle(pending: &mut BTreeMap<u64, Call>, line: &str) -> Option<()> {
    let Response { id, payload, .. } = read::<Response<'_, &RawValue>>(line).ok()?;
    let call = pending.remove(&id.try_parse_inner_as_number().ok()?)?;
    (call.settle)(match payload {
        ResponsePayload::Success(value) => Ok(*value),
        ResponsePayload::Error(error) =>
            Err(FixtureError::Refused { code: error.code(), message: error.message().to_owned(), data: error.data().map(|data| read(data.get()).unwrap_or_else(|_| data.get().to_owned())) }),
    });
    Some(())
}

pub(crate) fn read<'json, T: Deserialize<'json>>(json: &'json str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(json))
}
