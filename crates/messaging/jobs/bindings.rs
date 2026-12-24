use core::pin::pin;
use std::io::{Error, ErrorKind};

use futures::future::{Fuse, FusedFuture, FutureExt};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec, LinesCodecError};

use crate::errors::{ErrorCode, JobsError};
use crate::job::{Completion, InitialPosition, Lease, Outcome};
use crate::postgres::Postgres;
use crate::worker::{Shutdown, Worker, WorkerConfig, WorkerEvent};

// --- [VALUES] --------------------------------------------------------------------------

const INTERRUPTED: Outcome = Outcome::Retry { delay: None };
const REQUEST_BYTES: usize = 1 << 20;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerOptions {
    pub source: Source,
    #[serde(default)]
    pub worker: WorkerConfig,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    Queue {
        url: String,
        pool_url: Option<String>,
        name: String,
    },
    Stream {
        url: String,
        pool_url: Option<String>,
        name: String,
        group: String,
        #[serde(default)]
        from: InitialPosition,
    },
}

impl WorkerOptions {
    pub async fn open(self) -> Result<Worker, JobsError> {
        let (Source::Queue { url, pool_url, .. } | Source::Stream { url, pool_url, .. }) = &self.source;
        let store = Postgres::connect_with(pool_url.as_ref().unwrap_or(url).parse()?).await?.with_notifications(url.parse()?);
        Ok(match self.source {
            Source::Queue { name, .. } => store.queue(name, self.worker),
            Source::Stream { name, group, from, .. } => store.stream(name, group, from, self.worker),
        })
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Complete(Completion),
    Shutdown(Shutdown),
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("the connection to the worker's client failed")]
    Connection { source: Error },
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

struct Held {
    lease: Lease,
    cancelled: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve(input: impl AsyncRead + Unpin, output: impl AsyncWrite + Unpin, stopped: impl Future<Output = ()>) -> Result<(), ServeError> {
    let mut requests = FramedRead::new(input, LinesCodec::new_with_max_length(REQUEST_BYTES));
    let mut events = FramedWrite::new(output, LinesCodec::new());
    let opening = requests.next().await.ok_or_else(|| ServeError::Connection { source: ErrorKind::UnexpectedEof.into() })??;
    let worker = decoded::<WorkerOptions>(&opening)?.open().await?;
    let mut stopped = pin!(stopped.fuse());
    let mut settling = pin!(Fuse::terminated());
    let mut held = None::<Held>;
    let (mut connected, mut stopping) = (true, false);
    let ended = loop {
        tokio::select! {
            biased;
            () = &mut stopped, if !stopped.is_terminated() => {
                stopping = true;
                worker.shutdown(Shutdown::default());
            }
            settled = &mut settling => match (settled, held.take()) {
                (Err(error), Some(Held { cancelled: false, .. })) if error.code() == Some(ErrorCode::LeaseExpired) => break Err(error),
                (Err(error @ JobsError::IncompleteShutdown { .. }), _) => break Err(error),
                (Err(JobsError::WorkerStopped { source: None }), _) if stopping => {}
                (Err(error), _) if error.code() != Some(ErrorCode::LeaseExpired) => return Err(error.into()),
                (Ok(()) | Err(_), _) => {}
            },
            line = requests.next(), if connected => {
                let pending = held.as_ref().filter(|_| settling.is_terminated());
                match line.transpose()?.map(|line| decoded::<Request>(&line)).transpose()? {
                    Some(Request::Shutdown(shutdown)) => {
                        stopping = true;
                        worker.shutdown(shutdown);
                    }
                    Some(Request::Complete(Completion { id, delivery, outcome })) => {
                        let Held { lease, cancelled } = pending.filter(|open| open.lease.id == id && open.lease.delivery == delivery).ok_or(JobsError::UnexpectedReply)?;
                        settling.set(worker.complete(lease.completion(if *cancelled { INTERRUPTED } else { outcome })).fuse());
                    }
                    None => {
                        pending.filter(|_| !stopping).into_iter().for_each(|open| settling.set(worker.complete(open.lease.completion(INTERRUPTED)).fuse()));
                        (connected, stopping) = (false, true);
                        worker.shutdown(Shutdown::default());
                    }
                }
            }
            event = worker.poll(u16::from(!stopping && held.is_none())) => {
                let event = match event {
                    Err(error @ JobsError::IncompleteShutdown { .. }) => break Err(error),
                    answered => answered?,
                };
                match &event {
                    WorkerEvent::Work(job) => held = Some(Held { lease: job.lease.clone(), cancelled: false }),
                    WorkerEvent::Cancel(cancel) => held.iter_mut().filter(|held| held.lease == cancel.lease).for_each(|held| held.cancelled = true),
                    WorkerEvent::Shutdown => break Ok(()),
                }
                if connected {
                    send(&mut events, &event).await?;
                }
            }
        }
    };
    if connected {
        send(&mut events, &WorkerEvent::Shutdown).await?;
    }
    Ok(ended?)
}

async fn send(events: &mut FramedWrite<impl AsyncWrite + Unpin, LinesCodec>, event: &WorkerEvent) -> Result<(), ServeError> {
    let mut line = serde_json::to_string(event).map_err(JobsError::from)?;
    line.retain(|letter| !matches!(letter, '\r' | '\n'));
    Ok(events.send(line).await?)
}

fn decoded<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}
