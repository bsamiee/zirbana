use core::future::{pending, ready};
use core::iter;
use core::num::NonZero;
use core::pin::pin;
use core::sync::atomic::Ordering;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::error::Report;
use std::io::{Error, ErrorKind};
use std::path::PathBuf;

use futures::stream::{self, StreamExt};
use md5::{Digest, Md5};
use schemars::schema_for;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::As;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::mpsc;
use tokio::time;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, Completion, InitialPosition, Outcome};
use crate::postgres::Postgres;
use crate::schedule::{FixedLength, PositiveDuration};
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
        request: u32,
        name: String,
        #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
        result: Option<Box<RawValue>>,
    },
    Sleep {
        delivery: Uuid,
        request: u32,
        #[serde(deserialize_with = "As::<FixedLength>::deserialize")]
        #[schemars(with = "String")]
        duration: Duration,
    },
    Wait {
        delivery: Uuid,
        request: u32,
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
        request: u32,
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
    Connection {
        #[from]
        source: Error,
    },
    #[error("the client speaks worker protocol {}, and the engine at {} speaks {}. Install the same version of both", client.as_deref().unwrap_or("none"), engine.display(), protocol())]
    Protocol { client: Option<String>, engine: PathBuf },
    #[error(transparent)]
    Worker(#[from] JobsError),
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
    let (mut requests, mut stopped) = (BufReader::new(input).lines(), pin!(stopped));
    let ((starting, started), (lines, outgoing)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let options = tokio::select! {
        biased;
        () = &mut stopped => None,
        line = requests.next_line() => Some(opening(&line?.ok_or_else(|| Error::from(ErrorKind::UnexpectedEof))?)?),
    };
    let Some(WorkerOptions { source, worker: config, slots, .. }) = options else {
        drop(lines);
        return write(output, outgoing).await;
    };
    let (stop, grace_period) = (&CancellationToken::new(), config.grace_period.get());
    let mut connected = pin!(async {
        tokio::select! {
            biased;
            ended = write(output, outgoing) => ended,
            ended = read(requests, started, stop) => ended,
            () = async {
                stopped.await;
                stop.cancel();
                pending().await
            } => Ok(()),
        }
    });
    let opened = tokio::select! {
        biased;
        ended = &mut connected => return ended,
        opened = stop.run_until_cancelled(source.open(config)) => opened.transpose()?,
    };
    let mut working = pin!(async move {
        match opened {
            Some(worker) => worker.run(slots, stop.cancelled(), async |delivery| handle(delivery, &starting, &lines).await).await,
            None => Ok(()),
        }
    });
    let (finished, ended) = tokio::select! {
        biased;
        finished = &mut working => (finished, time::timeout(grace_period, connected).await.unwrap_or_else(|elapsed| Err(Error::from(elapsed).into()))),
        ended = &mut connected => {
            stop.cancel();
            (working.await, ended)
        }
    };
    finished.map_err(ServeError::from).and(ended)
}

fn opening(line: &str) -> Result<WorkerOptions, ServeError> {
    let Spoken { protocol: client } = decoded(line)?;
    match client {
        Some(spoken) if spoken == protocol() => Ok(decoded(line)?),
        client => Err(ServeError::Protocol { client, engine: env::current_exe().unwrap_or_default() }),
    }
}

async fn read(
    mut requests: Lines<BufReader<impl AsyncRead + Unpin>>,
    mut started: mpsc::UnboundedReceiver<(Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>)>,
    stop: &CancellationToken,
) -> Result<(), ServeError> {
    let mut handlers = BTreeMap::<Uuid, mpsc::UnboundedSender<_>>::new();
    while let Some(line) = requests.next_line().await? {
        let (delivery, request) = match decoded(&line) {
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
        handlers.retain(|_, handler| !handler.is_closed());
        handlers.extend(iter::from_fn(|| started.try_recv().ok()));
        drop(handlers.get(&delivery).map(|handler| handler.send(request)));
    }
    Ok(())
}

async fn write(mut output: impl AsyncWrite + Unpin, mut lines: mpsc::UnboundedReceiver<serde_json::Result<Vec<u8>>>) -> Result<(), ServeError> {
    let last = serde_json::to_vec(&Response::Event(WorkerEvent::Shutdown));
    let mut outgoing = stream::poll_fn(|context| lines.poll_recv(context)).chain(stream::once(ready(last)));
    while let Some(encoded) = outgoing.next().await {
        let mut line = encoded.map_err(JobsError::from)?;
        line.retain(|byte| !matches!(byte, b'\r' | b'\n'));
        line.push(b'\n');
        output.write_all(&line).await?;
        output.flush().await?;
    }
    Ok(())
}

async fn handle(
    delivery: &Delivery<'_>,
    starting: &mpsc::UnboundedSender<(Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>)>,
    lines: &mpsc::UnboundedSender<serde_json::Result<Vec<u8>>>,
) -> Outcome {
    delivery.cooperative.store(true, Ordering::Relaxed);
    let (lease, (handler, mut requests)) = (delivery.envelope().lease, mpsc::unbounded_channel());
    let respond = |response: Response| drop(lines.send(serde_json::to_vec(&response)));
    drop(starting.send((lease.delivery, handler)));
    drop(lines.send(serde_json::to_vec(&BTreeMap::from([("work", delivery.envelope())]))));
    let cancelling = async {
        respond(Response::Event(WorkerEvent::Cancel(Cancellation { lease, reason: delivery.reason().await })));
        pending().await
    };
    let answering = async {
        let mut numbers = BTreeMap::new();
        loop {
            let (request, recorded) = match requests.recv().await {
                Some(Ok(Request::Complete(Completion { outcome, .. }))) => break outcome,
                Some(Ok(Request::Step { request, name, result, .. })) => {
                    let number = numbers.get(&request).copied().map_or_else(|| delivery.begin_step(&name).inspect(|&number| _ = numbers.insert(request, number)), Ok);
                    (request, match number {
                        Ok(number) => delivery.worker.step(&lease, &name, number, result).await,
                        Err(refused) => Err(refused),
                    })
                }
                Some(Ok(Request::Sleep { request, duration, .. })) => (request, delivery.sleep(duration).await.and_then(|woke| Ok(woke.then(|| to_raw_value(&true)).transpose()?))),
                Some(Ok(Request::Wait { request, name, timeout, .. })) => (request, delivery.wait(&name, timeout).await.and_then(|received| Ok(received.as_ref().map(to_raw_value).transpose()?))),
                Some(Err(malformed)) => {
                    let reason = Report::new(&malformed).to_string();
                    tracing::error!(job = %lease.id, delivery = %lease.delivery, reason, "Worker client sent a message that cannot be read");
                    respond(Response::Refused { delivery: lease.delivery, code: ErrorCode::InvalidArgument });
                    break Outcome::Failed { reason: Some(reason) };
                }
                Some(Ok(Request::Shutdown)) | None => break Err::<(), _>(ServeError::from(Error::from(ErrorKind::ConnectionAborted))).into(),
            };
            match recorded {
                Ok(result) => {
                    respond(Response::Recorded { delivery: lease.delivery, request, result });
                    if delivery.released.load(Ordering::Relaxed) {
                        break Outcome::Completed;
                    }
                }
                Err(failure) => {
                    respond(Response::Refused { delivery: lease.delivery, code: failure.code().unwrap_or(ErrorCode::Refused) });
                    break Err::<(), _>(failure).into();
                }
            }
        }
    };
    tokio::select! {
        biased;
        outcome = answering => outcome,
        outcome = cancelling => outcome,
    }
}

fn decoded<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}
