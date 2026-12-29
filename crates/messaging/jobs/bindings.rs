use core::future::{pending, ready};
use core::{iter, num::NonZero, pin::pin, sync::atomic::Ordering};
use std::io::{Error, ErrorKind};
use std::path::PathBuf;
use std::{collections::BTreeMap, env, error::Report};

use futures::future::FutureExt;
use futures::stream::{self, FuturesUnordered, StreamExt};
use md5::{Digest, Md5};
use schemars::schema_for;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::{sync::mpsc, time};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, InitialPosition, Outcome};
use crate::postgres::Postgres;
use crate::worker::{Worker, WorkerConfig, WorkerEvent};
use crate::workflow::{Answer, Ask, Call, Delivery, OpenEffect, Question, RequestMode, Settlement};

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
    Ask(Ask),
    Decoded { delivery: Uuid, request: u32 },
    Check { delivery: Uuid, request: u32, within: Option<u32> },
    Completed { delivery: Uuid, request: u32 },
    Failed { delivery: Uuid, request: u32, reason: Option<String> },
    Shutdown,
}

#[derive(Deserialize)]
struct ProtocolVersion {
    protocol: Option<String>,
}

#[derive(Deserialize)]
struct DeliveryId {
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
        #[serde(skip_serializing_if = "Option::is_none")]
        step: Option<Uuid>,
        #[serde(skip_serializing_if = "Option::is_none")]
        effect: Option<OpenEffect>,
    },
    Refused {
        delivery: Uuid,
        request: u32,
        reason: String,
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

const fn one() -> NonZero<u16> { NonZero::<u16>::MIN }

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
        line = requests.next_line() => Some(decode_options(&line?.ok_or_else(|| Error::from(ErrorKind::UnexpectedEof))?)?),
    };
    let Some(WorkerOptions { source, worker: config, slots, .. }) = options else {
        drop(lines);
        return write_responses(output, outgoing).await;
    };
    let (stop, grace_period) = (&CancellationToken::new(), config.grace_period.get());
    let mut connected = pin!(async {
        tokio::select! {
            biased;
            ended = write_responses(output, outgoing) => ended,
            ended = route_requests(requests, started, stop) => ended,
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
            Some(worker) => worker.run(slots, stop.cancelled(), async |delivery| handle_delivery(delivery, &starting, &lines).await).await,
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

fn decode_options(line: &str) -> Result<WorkerOptions, ServeError> {
    let ProtocolVersion { protocol: client } = decode(line)?;
    match client {
        Some(spoken) if spoken == protocol() => Ok(decode(line)?),
        client => Err(ServeError::Protocol { client, engine: env::current_exe().unwrap_or_default() }),
    }
}

async fn route_requests(
    mut requests: Lines<BufReader<impl AsyncRead + Unpin>>,
    mut started: mpsc::UnboundedReceiver<(Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>)>,
    stop: &CancellationToken,
) -> Result<(), ServeError> {
    let mut handlers = BTreeMap::<Uuid, mpsc::UnboundedSender<_>>::new();
    while let Some(line) = requests.next_line().await? {
        let (delivery, request) = match decode(&line) {
            Ok(Request::Shutdown) => {
                stop.cancel();
                continue;
            }
            Ok(
                request @ (Request::Complete(Completion { delivery, .. })
                | Request::Ask(Ask { delivery, .. })
                | Request::Decoded { delivery, .. }
                | Request::Check { delivery, .. }
                | Request::Completed { delivery, .. }
                | Request::Failed { delivery, .. }),
            ) => (delivery, Ok(request)),
            Err(malformed) => match decode::<BTreeMap<String, DeliveryId>>(&line).ok().and_then(|stated| stated.into_values().next()) {
                Some(DeliveryId { delivery }) => (delivery, Err(malformed)),
                None => return Err(malformed.into()),
            },
        };
        handlers.retain(|_, handler| !handler.is_closed());
        handlers.extend(iter::from_fn(|| started.try_recv().ok()));
        drop(handlers.get(&delivery).map(|handler| handler.send(request)));
    }
    Ok(())
}

async fn write_responses(mut output: impl AsyncWrite + Unpin, mut lines: mpsc::UnboundedReceiver<serde_json::Result<Vec<u8>>>) -> Result<(), ServeError> {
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

async fn handle_delivery(
    delivery: &Delivery<'_>,
    starting: &mpsc::UnboundedSender<(Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>)>,
    lines: &mpsc::UnboundedSender<serde_json::Result<Vec<u8>>>,
) -> Outcome {
    delivery.cooperative.store(true, Ordering::Relaxed);
    let (lease, (handler, mut requests)) = (delivery.envelope().lease, mpsc::unbounded_channel());
    let respond = |response: Response| drop(lines.send(serde_json::to_vec(&response)));
    drop(starting.send((lease.delivery, handler)));
    drop(lines.send(serde_json::to_vec(&BTreeMap::from([("work", delivery.envelope())]))));
    let cancel = |reason| respond(Response::Event(WorkerEvent::Cancel(Cancellation { lease, reason })));
    let cancelling = async {
        cancel(delivery.cancellation_reason().await);
        pending().await
    };
    let answering = async {
        let address = (lease.id, lease.delivery);
        let ask = |request, call| {
            let answer = match call {
                Some(command) => delivery.worker.call(address, command).left_future(),
                None => async {
                    let postgres = delivery.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "read a transaction outcome" })?;
                    let completed = postgres.has_completed(&lease).await?;
                    Ok(Answer::Recorded(to_raw_value(&completed).map_err(JobsError::from)?))
                }
                .right_future(),
            };
            answer.map(move |result| (request, result))
        };
        let mut asked = FuturesUnordered::new();
        let recorded = |request, result, step, effect| respond(Response::Recorded { delivery: lease.delivery, request, result, step, effect });
        loop {
            tokio::select! {
                biased;
                Some((request, answer)) = asked.next() => match answer {
                    Ok(Answer::Recorded(result)) => recorded(request, Some(result), None, None),
                    Ok(Answer::Opened { step, effect }) => recorded(request, None, Some(step), effect),
                    Ok(Answer::Ready) => recorded(request, None, None, None),
                    Ok(Answer::Settled) => {
                        cancel(CancellationReason::Suspended);
                        *delivery.settlement.lock() = Settlement::Suspended;
                        break Outcome::Completed;
                    }
                    Err(failure) if JobsError::code(&failure) == Some(ErrorCode::LeaseExpired) => {}
                    Err(failure) => respond(Response::Refused { delivery: lease.delivery, request, reason: Report::new(failure).to_string() }),
                },
                line = requests.recv() => match line {
                    Some(Ok(Request::Ask(step))) => asked.push(ask(step.request, Some(Question::Ask(step, RequestMode::Typed)))),
                    Some(Ok(Request::Decoded { request, .. })) => delivery.worker.tell(address, Call::Decoded(request)),
                    Some(Ok(Request::Check { request, within, .. })) => asked.push(ask(request, Some(Question::Check { within }))),
                    Some(Ok(Request::Completed { request, .. })) => asked.push(ask(request, None)),
                    Some(Ok(Request::Failed { request, reason, .. })) => delivery.worker.tell(address, Call::Fail { request, reason }),
                    Some(Ok(Request::Complete(Completion { id, outcome, .. }))) if id == lease.id => break outcome,
                    Some(Ok(Request::Complete(_))) => {}
                    Some(Err(malformed)) => {
                        let reason = Report::new(malformed).to_string();
                        tracing::error!(job = %lease.id, delivery = %lease.delivery, reason, "Worker client sent a message that cannot be read");
                        cancel(CancellationReason::Lost);
                        break Outcome::Failed { reason: Some(reason) };
                    }
                    Some(Ok(Request::Shutdown)) | None => break Err::<(), _>(ServeError::from(Error::from(ErrorKind::ConnectionAborted))).into(),
                },
            }
        }
    };
    tokio::select! {
        biased;
        outcome = answering => outcome,
        outcome = cancelling => outcome,
    }
}

fn decode<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}
