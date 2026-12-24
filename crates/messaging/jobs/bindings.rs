use core::cell::RefCell;
use core::num::NonZero;
use core::pin::pin;
use core::sync::atomic::Ordering;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};

use futures::future::{FusedFuture, FutureExt};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec, LinesCodecError};
use tokio_util::sync::CancellationToken;

use crate::errors::JobsError;
use crate::job::{Cancellation, Completion, InitialPosition, Outcome};
use crate::postgres::Postgres;
use crate::worker::{Worker, WorkerConfig, WorkerEvent};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerOptions {
    pub source: Source,
    #[serde(default)]
    pub worker: WorkerConfig,
    #[serde(default = "one")]
    pub slots: NonZero<u16>,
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

const fn one() -> NonZero<u16> { NonZero::<u16>::MIN }

impl Source {
    pub async fn open(self, config: WorkerConfig) -> Result<Worker, JobsError> {
        let (Self::Queue { url, pool_url, .. } | Self::Stream { url, pool_url, .. }) = &self;
        let store = Postgres::connect_with(pool_url.as_ref().unwrap_or(url).parse()?).await?.with_notifications(url.parse()?);
        Ok(match self {
            Self::Queue { name, .. } => store.queue(name, config),
            Self::Stream { name, group, from, .. } => store.stream(name, group, from, config),
        })
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Complete(Completion),
    Shutdown,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve(input: impl AsyncRead + Unpin, output: impl AsyncWrite + Unpin, stopped: impl Future<Output = ()>) -> Result<(), ServeError> {
    let mut requests = FramedRead::new(input, LinesCodec::new_with_max_length(1 << 20));
    let mut lines = FramedWrite::new(output, LinesCodec::new());
    let opening = requests.next().await.ok_or_else(|| ServeError::Connection { source: ErrorKind::UnexpectedEof.into() })??;
    let WorkerOptions { source, worker: config, slots } = decoded(&opening)?;
    let worker = source.open(config).await?;
    let (events, mut outgoing) = mpsc::unbounded_channel();
    let (settling, stop) = (RefCell::new(Some(BTreeMap::<String, oneshot::Sender<Outcome>>::new())), CancellationToken::new());
    let mut reading = pin!(
        async {
            while let Some(line) = requests.next().await {
                match decoded(&line?)? {
                    Request::Shutdown => stop.cancel(),
                    Request::Complete(Completion { delivery, outcome, .. }) => {
                        let handled = settling.borrow_mut().as_mut().and_then(|open| open.remove(&delivery)).ok_or(JobsError::UnexpectedReply)?;
                        _ = handled.send(outcome);
                    }
                }
            }
            Ok::<_, ServeError>(())
        }
        .fuse()
    );
    let mut writing = pin!(
        async {
            while let Some(event) = outgoing.recv().await {
                lines.send(serde_json::to_string(&event).map_err(JobsError::from)?.replace(['\r', '\n'], "")).await?;
                if matches!(event, WorkerEvent::Shutdown) {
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
        let lease = &delivery.envelope().lease;
        let (settle, mut settled) = oneshot::channel();
        let is_connected = settling.borrow_mut().as_mut().map(|open| open.insert(lease.delivery.clone(), settle)).is_some();
        drop(events.send(WorkerEvent::Work(delivery.envelope().clone())));
        let answered = tokio::select! {
            answered = &mut settled => answered,
            reason = delivery.reason(), if is_connected => {
                drop(events.send(WorkerEvent::Cancel(Cancellation { lease: lease.clone(), reason })));
                settled.await
            }
        };
        answered.unwrap_or(Outcome::Retry { delay: None })
    }));
    let mut disconnected = None;
    let result = loop {
        let ended = tokio::select! {
            biased;
            finished = &mut working => break finished,
            ended = &mut reading, if !reading.is_terminated() => ended,
            ended = &mut writing, if !writing.is_terminated() => ended,
        };
        disconnected.get_or_insert(ended);
        drop(settling.take());
        stop.cancel();
    };
    match disconnected {
        Some(ended) => result.map_err(ServeError::from).and(ended),
        None => {
            drop(events.send(WorkerEvent::Shutdown));
            writing.await?;
            Ok(result?)
        }
    }
}

fn decoded<T: DeserializeOwned>(line: &str) -> Result<T, JobsError> {
    let mut text = serde_json::Deserializer::from_str(line);
    let value = serde_path_to_error::deserialize(&mut text)?;
    text.end()?;
    Ok(value)
}
