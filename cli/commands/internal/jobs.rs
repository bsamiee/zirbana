use core::pin::pin;
use std::io;

use futures::FutureExt;
use futures::future::{Fuse, FusedFuture};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::signal::unix::SignalKind;
use zirbana::decoding::read;
use zirbana_jobs::bindings::WorkerOptions;
use zirbana_jobs::{Completion, ErrorCode, JobsError, Lease, Outcome, Poll, Shutdown, WorkerEvent};
use zirbana_terminal::process::wait_for_signal;
use zirbana_terminal::standard_streams::{Reader, Writer};

use crate::errors::{Action, CliError};

// --- [VALUES] --------------------------------------------------------------------------

const INTERRUPTED: Outcome = Outcome::Retry { delay: None };

// --- [TYPES] ---------------------------------------------------------------------------

struct Active {
    lease: Lease,
    cancelled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Request {
    Complete(Completion),
    Shutdown(Shutdown),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn emit(output: &mut Writer, event: &WorkerEvent) -> Result<(), CliError> {
    let mut message = serde_json::to_vec(event).map_err(JobsError::from)?;
    message.retain(|byte| !matches!(byte, b'\r' | b'\n'));
    message.push(b'\n');
    let written = async {
        output.write_all(&message).await?;
        output.flush().await
    };
    written.await.map_err(|source| CliError::Io { action: Action::Worker, source })
}

pub(super) async fn run() -> Result<(), CliError> {
    let mut input = BufReader::new(Reader::stdin()?).lines();
    let mut output = Writer::stdout()?;
    let signal = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
    let mut signal = pin!(signal);
    let failure = |source| CliError::Io { action: Action::Worker, source };
    let first = input.next_line().await.map_err(failure)?.ok_or_else(|| failure(io::ErrorKind::UnexpectedEof.into()))?;
    let options = read::<WorkerOptions>(first.as_bytes()).map_err(JobsError::from)?;
    let worker = options.open().await?;
    let mut settling = pin!(Fuse::terminated());
    let mut active = None::<Active>;
    let (mut connected, mut stopping) = (true, false);
    let result = loop {
        let slots = u16::from(!stopping && active.is_none());
        tokio::select! {
            biased;
            _ = &mut signal, if !stopping => {
                stopping = true;
                worker.shutdown(Shutdown::default());
            }
            settled = &mut settling => {
                let cancelled = active.take().is_some_and(|held| held.cancelled);
                match settled {
                    Err(error) if error.code() == Some(ErrorCode::LeaseExpired) => {
                        if !cancelled {
                            break Err(error);
                        }
                    }
                    Err(JobsError::WorkerStopped { source: None }) if stopping => (),
                    Err(error @ JobsError::IncompleteShutdown { .. }) => break Err(error),
                    settled => settled?,
                }
            }
            line = input.next_line(), if connected => {
                let request = line.map_err(failure)?.map(|line| read::<Request>(line.as_bytes())).transpose().map_err(JobsError::from)?;
                let pending = active.as_ref().filter(|_| settling.is_terminated());
                match request {
                    Some(Request::Shutdown(shutdown)) => {
                        stopping = true;
                        worker.shutdown(shutdown);
                    }
                    Some(Request::Complete(result)) => {
                        let Active { lease, cancelled } = pending.filter(|held| held.lease.id == result.id && held.lease.delivery == result.delivery).ok_or(JobsError::UnexpectedReply)?;
                        let outcome = if *cancelled { INTERRUPTED } else { result.outcome };
                        settling.set(worker.complete(lease.completion(outcome)).fuse());
                    }
                    None => {
                        connected = false;
                        if let Some(Active { lease, .. }) = pending && !stopping {
                            settling.set(worker.complete(lease.completion(INTERRUPTED)).fuse());
                        }
                        stopping = true;
                        worker.shutdown(Shutdown::default());
                    }
                }
            }
            event = worker.poll(Poll { slots }) => {
                let event = match event {
                    Err(error @ JobsError::IncompleteShutdown { .. }) => break Err(error),
                    other => other?,
                };
                match &event {
                    WorkerEvent::Work(job) => active = Some(Active { lease: job.lease.clone(), cancelled: false }),
                    WorkerEvent::Cancel(cancel) => active.iter_mut().filter(|held| held.lease == cancel.lease).for_each(|held| held.cancelled = true),
                    WorkerEvent::Shutdown => break Ok(()),
                }
                if connected {
                    emit(&mut output, &event).await?;
                }
            }
        }
    };
    if connected {
        emit(&mut output, &WorkerEvent::Shutdown).await?;
    }
    Ok(result?)
}
