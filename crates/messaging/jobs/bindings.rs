use core::cell::RefCell;
use core::future::pending;
use core::num::NonZero;
use core::pin::pin;
use core::sync::atomic::Ordering;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::io::{Error, ErrorKind};
use std::path::PathBuf;

use futures::SinkExt;
use futures::future::{FusedFuture, FutureExt};
use futures::stream::{self, StreamExt};
use md5::{Digest, Md5};
use schemars::schema_for;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec, LinesCodecError};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, Completion, InitialPosition, Outcome};
use crate::postgres::Postgres;
use crate::worker::state_machine::Recorded;
use crate::worker::{Worker, WorkerConfig, WorkerEvent};
use crate::workflow::Delivery;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerOptions {
    pub protocol: String,
    pub source: Source,
    #[serde(default)]
    pub worker: WorkerConfig,
    #[serde(default = "one")]
    pub slots: NonZero<u16>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub url: String,
    pub pool_url: Option<String>,
    pub name: String,
    pub group: Option<Group>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub from: InitialPosition,
}

const fn one() -> NonZero<u16> { NonZero::<u16>::MIN }

impl Source {
    pub async fn open(self, config: WorkerConfig) -> Result<Worker, JobsError> {
        let Self { url, pool_url, name, group } = self;
        let store = Postgres::connect_with(pool_url.as_ref().unwrap_or(&url).parse()?).await?.with_notifications(url.parse()?);
        Ok(match group {
            None => store.queue(name, config),
            Some(Group { name: group, from }) => store.stream(name, group, from, config),
        })
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Request {
    Complete(Completion),
    Step {
        delivery: Uuid,
        name: String,
        #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
        result: Option<Box<RawValue>>,
    },
    Sleep {
        delivery: Uuid,
        duration: PositiveDuration,
    },
    Wait {
        delivery: Uuid,
        name: String,
        timeout: PositiveDuration,
    },
    Shutdown,
}

#[derive(Deserialize)]
struct Spoken {
    protocol: Option<String>,
}

#[derive(Deserialize)]
struct Addressed {
    delivery: Uuid,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Response {
    Recorded {
        delivery: Uuid,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Box<RawValue>>,
    },
    Refused {
        delivery: Uuid,
        code: ErrorCode,
    },
    #[serde(untagged)]
    Event(WorkerEvent),
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("the connection to the worker's client failed")]
    Connection { source: Error },
    #[error("the client speaks worker protocol {}, and the engine at {} speaks {}. Install the same version of both", client.as_deref().unwrap_or("none"), engine.display(), protocol())]
    Protocol { client: Option<String>, engine: PathBuf },
    #[error(transparent)]
    Worker(#[from] JobsError),
}

impl From<LinesCodecError> for ServeError {
    fn from(error: LinesCodecError) -> Self {
        let source = match error {
            LinesCodecError::Io(source) => source,
            exceeded @ LinesCodecError::MaxLineLengthExceeded => Error::new(ErrorKind::InvalidData, exceeded),
        };
        Self::Connection { source }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn protocol() -> String {
    let mut messages = schema_for!((WorkerOptions, Request, Response)).to_value();
    messages.sort_all_objects();
    let [first, second, third, fourth, ..] = <[u8; 16]>::from(Md5::digest(messages.to_string()));
    format!("{:08x}", u32::from_be_bytes([first, second, third, fourth]))
}

pub async fn serve(input: impl AsyncRead + Unpin, output: impl AsyncWrite + Unpin, stopped: impl Future<Output = ()>) -> Result<(), ServeError> {
    let (mut requests, mut lines, mut stopped) = (FramedRead::new(input, LinesCodec::new()), FramedWrite::new(output, LinesCodec::new()), pin!(stopped));
    let opening = async {
        let line = requests.next().await.ok_or_else(|| ServeError::Connection { source: ErrorKind::UnexpectedEof.into() })??;
        let Spoken { protocol: client } = decoded(&line)?;
        if client.as_ref() != Some(&protocol()) {
            return Err(ServeError::Protocol { client, engine: env::current_exe().unwrap_or_default() });
        }
        let WorkerOptions { source, worker, slots, .. } = decoded(&line)?;
        let grace_period = worker.grace_period.get();
        let draining = async {
            while let Some(request) = requests.next().await {
                if matches!(decoded(&request?), Ok(Request::Shutdown)) {
                    break;
                }
            }
            Ok::<_, ServeError>(())
        };
        tokio::select! {
            opened = source.open(worker) => Ok(Some((opened?, slots, grace_period))),
            drained = draining => drained.map(|()| None),
        }
    };
    let opened = tokio::select! {
        biased;
        () = &mut stopped => None,
        opened = opening => opened?,
    };
    match opened {
        None => write(&mut lines, &Response::Event(WorkerEvent::Shutdown)).await,
        Some(worker) => exchange(worker, requests, lines, stopped).await,
    }
}

async fn exchange(
    (worker, slots, grace_period): (Worker, NonZero<u16>, Duration),
    mut requests: FramedRead<impl AsyncRead + Unpin, LinesCodec>,
    mut lines: FramedWrite<impl AsyncWrite + Unpin, LinesCodec>,
    stopped: impl Future<Output = ()>,
) -> Result<(), ServeError> {
    let (handlers, stop) = (RefCell::new(Some(BTreeMap::<Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>>::new())), CancellationToken::new());
    let (responses, mut outgoing) = mpsc::unbounded_channel();
    let announce = |event| drop(responses.send(Response::Event(event)));
    let mut reading = pin!(
        async {
            while let Some(line) = requests.next().await {
                let line = line?;
                let (delivery, request) = match decoded::<Request>(&line) {
                    Ok(Request::Shutdown) => {
                        stop.cancel();
                        continue;
                    }
                    Ok(request @ (Request::Complete(Completion { delivery, .. }) | Request::Step { delivery, .. } | Request::Sleep { delivery, .. } | Request::Wait { delivery, .. })) =>
                        (delivery, Ok(request)),
                    Err(malformed) => match decoded::<BTreeMap<String, Addressed>>(&line).ok().and_then(|stated| stated.into_values().next()) {
                        Some(Addressed { delivery }) => (delivery, Err(malformed)),
                        None => return Err(malformed.into()),
                    },
                };
                drop(handlers.borrow().as_ref().and_then(|open| open.get(&delivery)).map(|handler| handler.send(request)));
            }
            Ok::<_, ServeError>(())
        }
        .fuse()
    );
    let mut writing = pin!(
        async {
            while let Some(response) = outgoing.recv().await {
                write(&mut lines, &response).await?;
                if matches!(response, Response::Event(WorkerEvent::Shutdown)) {
                    break;
                }
            }
            Ok::<_, ServeError>(())
        }
        .fuse()
    );
    let stopping = async {
        tokio::select! {
            () = stopped => {}
            () = stop.cancelled() => {}
        }
    };
    let mut working = pin!(worker.run(slots, stopping, async |delivery| {
        delivery.cooperative.store(true, Ordering::Relaxed);
        let lease = delivery.envelope().lease;
        let (handler, operations) = mpsc::unbounded_channel();
        drop(handlers.borrow_mut().as_mut().map(|open| {
            announce(WorkerEvent::Work(delivery.envelope().clone()));
            open.retain(|_, running| !running.is_closed());
            open.insert(lease.delivery, handler)
        }));
        let cancelling = async {
            let reason = delivery.reason().await;
            announce(WorkerEvent::Cancel(Cancellation { lease, reason }));
            pending().await
        };
        tokio::select! {
            biased;
            outcome = handled(delivery, operations, &responses) => outcome,
            outcome = cancelling => outcome,
        }
    }));
    let mut disconnected = None;
    let finished = loop {
        let ended = tokio::select! {
            biased;
            finished = &mut working => break finished,
            ended = &mut reading, if !reading.is_terminated() => {
                drop(handlers.take());
                ended
            }
            ended = &mut writing, if !writing.is_terminated() => ended,
        };
        stop.cancel();
        disconnected.get_or_insert(ended);
    };
    let ended = match disconnected {
        Some(ended) => ended,
        None => {
            announce(WorkerEvent::Shutdown);
            time::timeout(grace_period, writing).await.unwrap_or_else(|elapsed| Err(ServeError::Connection { source: elapsed.into() }))
        }
    };
    finished.map_err(ServeError::from).and(ended)
}

async fn handled(delivery: &Delivery<'_>, mut operations: mpsc::UnboundedReceiver<Result<Request, JobsError>>, responses: &mpsc::UnboundedSender<Response>) -> Outcome {
    let lease = delivery.envelope().lease;
    let answered = |recorded: Recorded| {
        let (response, outcome) = match recorded {
            Ok(result) => (Response::Recorded { delivery: lease.delivery, result }, delivery.released.load(Ordering::Relaxed).then_some(Outcome::Completed)),
            Err(failure) => (Response::Refused { delivery: lease.delivery, code: failure.code().unwrap_or(ErrorCode::Refused) }, Some(Outcome::from(Err::<(), _>(failure)))),
        };
        drop(responses.send(response));
        outcome
    };
    let outcomes = stream::poll_fn(|context| operations.poll_recv(context)).filter_map(async |request| match request {
        Err(malformed) => answered(Err(malformed)),
        Ok(Request::Complete(Completion { outcome, .. })) => Some(outcome),
        Ok(Request::Step { name, result, .. }) => answered(delivery.worker.step(&lease, &name, result).await),
        Ok(Request::Sleep { duration, .. }) => answered(delivery.sleep(duration).await.and_then(|woke| Ok(woke.then(|| to_raw_value(&true)).transpose()?))),
        Ok(Request::Wait { name, timeout, .. }) => answered(delivery.wait(&name, timeout).await.and_then(|received| Ok(received.as_ref().map(to_raw_value).transpose()?))),
        Ok(Request::Shutdown) => None,
    });
    pin!(outcomes).next().await.unwrap_or_else(|| Outcome::from(Err::<(), _>(ServeError::Connection { source: ErrorKind::ConnectionAborted.into() })))
}

fn decoded<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}

async fn write(lines: &mut FramedWrite<impl AsyncWrite + Unpin, LinesCodec>, response: &Response) -> Result<(), ServeError> {
    let mut line = serde_json::to_string(response).map_err(JobsError::from)?;
    line.retain(|character| !matches!(character, '\r' | '\n'));
    Ok(lines.send(line).await?)
}
