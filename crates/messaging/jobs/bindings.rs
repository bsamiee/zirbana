use core::future::{pending, ready};
use core::{iter, mem::DropGuard, num::NonZero, pin::pin};
use std::io::{Error, ErrorKind};
use std::path::PathBuf;
use std::{collections::BTreeMap, env, error::Report};

use futures::future::FutureExt;
use futures::stream::{self, FuturesUnordered, StreamExt};
use md5::{Digest, Md5};
use schemars::schema_for;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::mpsc;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_resources::DatabaseUrl;

use crate::configuration::WorkerConfig;
use crate::errors::{self, ErrorCode, JobsError, Pause};
use crate::job::{CancellationReason, Envelope, InitialPosition, Outcome};
use crate::postgres::Postgres;
use crate::worker::{Revocation, Worker, delivery::Delivery};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Initialize {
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
        let direct = DatabaseUrl::from(url);
        let pooled = pool_url.map_or_else(|| direct.clone(), DatabaseUrl::from);
        let store = Postgres::open(direct.parse()?, pooled.parse()?).await?;
        Ok(match group {
            None => store.queue(name, config),
            Some(Group { name: group, from }) => store.stream(name, group, from, config),
        })
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Request {
    Call { delivery: Uuid, request: u32, action: Action },
    End { delivery: Uuid, request: u32, failure: Option<Failure> },
    Complete { delivery: Uuid, outcome: Outcome },
    Shutdown,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Failure {
    pub reason: Option<String>,
    #[serde(deserialize_with = "ErrorCode::deserialize_state")]
    #[schemars(with = "Option<String>")]
    pub code: Option<ErrorCode>,
}

impl From<Failure> for errors::Failure {
    fn from(Failure { reason, code }: Failure) -> Self { Self { reason, code } }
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
pub enum Response<'delivery> {
    Work(&'delivery Envelope),
    Answer { delivery: Uuid, request: u32, value: Answer },
    Refused { delivery: Uuid, request: u32, reason: String },
    Cancel { delivery: Uuid, reason: CancellationReason },
    Revoke { delivery: Uuid, reason: CancellationReason },
    Shutdown,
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
    let mut messages = schema_for!((Initialize, Request, Response<'_>)).to_value();
    messages.sort_all_objects();
    let [first, second, third, fourth, ..] = <[u8; 16]>::from(Md5::digest(messages.to_string()));
    format!("{:08x}", u32::from_be_bytes([first, second, third, fourth]))
}

pub async fn serve(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
    stopped: impl Future<Output = ()>,
    open: impl AsyncFnOnce(Source, WorkerConfig) -> Result<Worker, JobsError>,
) -> Result<(), ServeError> {
    let (mut requests, mut stopped) = (BufReader::new(input).lines(), pin!(stopped));
    let ((starting, started), (lines, outgoing)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let first = tokio::select! {
        biased;
        () = &mut stopped => None,
        line = requests.next_line() => Some(decode_initialize(&line?.ok_or_else(|| Error::from(ErrorKind::UnexpectedEof))?)?),
    };
    let Some(Initialize { source, worker: config, slots, .. }) = first else {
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
        opened = stop.run_until_cancelled(open(source, config)) => opened.transpose()?,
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

fn decode_initialize(line: &str) -> Result<Initialize, ServeError> {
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
            Ok(request @ (Request::Call { delivery, .. } | Request::End { delivery, .. } | Request::Complete { delivery, .. })) => (delivery, Ok(request)),
            Err(malformed) => match decode::<BTreeMap<String, DeliveryId>>(&line).ok().and_then(|messages| messages.into_values().next()) {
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
    let last = serde_json::to_vec(&Response::Shutdown);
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
    delivery: Delivery<'_>,
    starting: &mpsc::UnboundedSender<(Uuid, mpsc::UnboundedSender<Result<Request, JobsError>>)>,
    lines: &mpsc::UnboundedSender<serde_json::Result<Vec<u8>>>,
) -> Outcome {
    let (lease, (handler, mut requests)) = (delivery.envelope().lease, mpsc::unbounded_channel());
    let respond = |response: Response<'_>| drop(lines.send(serde_json::to_vec(&response)));
    drop(starting.send((lease.delivery, handler)));
    respond(Response::Work(delivery.envelope()));
    let (guard, mut revocation) = (&delivery.guard, delivery.guard.observe());
    let revoking = DropGuard::new(revocation.clone(), |latest| {
        let reason = latest.borrow().map_or(CancellationReason::Lost, |latest| latest.reason);
        respond(Response::Revoke { delivery: lease.delivery, reason });
    });
    let mut asked = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            Some((request, answer)) = asked.next() => match answer {
                Ok(value) => respond(Response::Answer { delivery: lease.delivery, request, value }),
                Err(Pause::Suspended) => {}
                Err(Pause::Failed(failure)) if failure.code() == Some(ErrorCode::LeaseExpired) => {}
                Err(Pause::Failed(failure)) => respond(Response::Refused { delivery: lease.delivery, request, reason: Report::new(failure).to_string() }),
            },
            line = requests.recv() => match line {
                Some(Ok(Request::Call { request, action, .. })) => asked.push(guard.ask(request, action).map(move |answer| (request, answer))),
                Some(Ok(Request::End { request, failure, .. })) => guard.end(request, failure.map(errors::Failure::from)),
                Some(Ok(Request::Complete { outcome, .. })) => {
                    let _revocation = DropGuard::dismiss(revoking);
                    break outcome;
                }
                Some(Err(malformed)) => {
                    let reason = Report::new(malformed).to_string();
                    tracing::error!(job = %lease.id, delivery = %lease.delivery, reason, "Worker client sent a message that cannot be read");
                    break Outcome::Failed { reason: Some(reason) };
                }
                Some(Ok(Request::Shutdown)) | None => break ServeError::from(Error::from(ErrorKind::ConnectionAborted)).into(),
            },
            Ok(()) = revocation.changed() => {
                let latest = *revocation.borrow();
                match latest {
                    Some(Revocation { reason: reason @ (CancellationReason::Timeout | CancellationReason::Expired), until }) if until > Instant::now() =>
                        respond(Response::Cancel { delivery: lease.delivery, reason }),
                    Some(Revocation { reason: CancellationReason::Lost | CancellationReason::Suspended, .. }) => break Outcome::Completed,
                    Some(Revocation { reason: CancellationReason::Timeout | CancellationReason::Expired | CancellationReason::Shutdown, .. }) | None => {}
                }
            }
        }
    }
}

fn decode<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::operation::{Action, Answer, Reservation};
