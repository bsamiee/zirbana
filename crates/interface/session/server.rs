use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::io;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};
use zirbana_document::session::{HoldParams, Label, ServeMethod};

use crate::protocol::{Messages, codec, decoded, requested, response};

#[derive(Debug)]
pub struct LeasePolicy {
    pub grace: Duration,
    pub idle: Duration,
}

enum Occupancy {
    Held(BTreeSet<usize>),
    Grace(Option<Instant>),
    Cleaning(BTreeMap<usize, oneshot::Sender<Result<(), ErrorObjectOwned>>>),
    Failed,
}

enum Event {
    Hold(usize, Label, oneshot::Sender<Result<(), ErrorObjectOwned>>),
    Disconnect(usize),
}

struct Connection<'server> {
    id: usize,
    events: &'server mpsc::UnboundedSender<Event>,
}

impl Drop for Connection<'_> {
    fn drop(&mut self) { drop(self.events.send(Event::Disconnect(self.id))); }
}

impl Connection<'_> {
    async fn run(self, socket: UnixStream) -> io::Result<()> {
        let mut messages = Messages::new(socket);
        let mut queued = VecDeque::new();
        let mut buffered = 0;
        while let Some(message) = match queued.pop_front() {
            Some((size, message)) => {
                buffered -= size;
                Some(message)
            }
            None => messages.receive().await?,
        } {
            let reply = match message {
                Ok(line) => {
                    let (id, parsed) = requested::<ServeMethod>(&line);
                    let outcome = match parsed.and_then(|(ServeMethod::Hold, params)| decoded::<HoldParams>(params.as_deref())) {
                        Ok(HoldParams { label }) => {
                            let (reply, mut admission) = oneshot::channel();
                            self.events.send(Event::Hold(self.id, label.clone(), reply)).map_err(|_| io::ErrorKind::BrokenPipe)?;
                            loop {
                                tokio::select! {
                                    biased;
                                    result = &mut admission => break result.map_err(|_| io::ErrorKind::BrokenPipe)?.map(|()| label),
                                    next = messages.receive() => match next? {
                                        Some(message) => {
                                            let size = message.as_ref().map_or(1, |line| line.len() + 1);
                                            buffered += size;
                                            if buffered > codec().max_length() {
                                                return Err(io::Error::other("too many pipelined session requests while waiting for admission"));
                                            }
                                            queued.push_back((size, message));
                                        }
                                        None => return Ok(()),
                                    },
                                }
                            }
                        }
                        Err(refused) => Err(refused),
                    };
                    response(outcome, id)
                }
                Err(code) => response::<()>(Err(code.into()), Id::Null),
            };
            messages.send(&reply).await?;
        }
        Ok(())
    }
}

pub async fn serve<T, E, C>(
    listener: UnixListener,
    policy: LeasePolicy,
    clean: impl AsyncFn(&Label) -> Result<(), C>,
    idle: impl AsyncFn() -> Result<T, E>,
    shutdown: impl Future<Output = Result<T, E>>,
) -> Result<T, E>
where
    E: Error + From<io::Error>,
    C: Error,
{
    let (events, mut incoming) = mpsc::unbounded_channel();
    let (mut connections, mut removals) = (FuturesUnordered::new(), FuturesUnordered::new());
    let (mut leases, mut next_connection) = (BTreeMap::new(), 0);
    let (mut free, mut exiting) = (Instant::now(), None);
    let remove = async |label: Label| {
        let outcome = clean(&label).await.inspect_err(|error| tracing::warn!(%label, %error, "session cleanup failed"));
        (label, outcome)
    };
    tokio::pin!(shutdown);
    let outcome = loop {
        let grace = leases.values().filter_map(|state| match state {
            Occupancy::Grace(at) => *at,
            _ => None,
        }).min();
        let quiet = leases.values().all(|state| matches!(state, Occupancy::Failed));
        let wake = grace.or_else(|| (quiet && exiting.is_none()).then(|| free.checked_add(policy.idle)).flatten());
        tokio::select! {
            biased;
            taken = &mut shutdown => break taken,
            Some(event) = incoming.recv() => match event {
                Event::Hold(connection, label, reply) => {
                    exiting = None;
                    tracing::debug!(%label, connection, "requested a session hold");
                    let state = leases.entry(label.clone()).or_insert_with(|| Occupancy::Held(BTreeSet::new()));
                    match state {
                        Occupancy::Failed => {
                            *state = Occupancy::Cleaning(BTreeMap::from([(connection, reply)]));
                            removals.push(remove(label));
                        }
                        Occupancy::Cleaning(waiting) => {
                            tracing::info!(%label, connection, "held pending cleanup");
                            waiting.insert(connection, reply);
                        }
                        Occupancy::Grace(_) => *state = Occupancy::Held(admitted(&label, [(connection, reply)])),
                        Occupancy::Held(holders) => holders.extend(admitted(&label, [(connection, reply)])),
                    }
                }
                Event::Disconnect(connection) => {
                    let now = Instant::now();
                    leases.iter_mut().for_each(|(label, state)| match state {
                        Occupancy::Held(holders) => {
                            if holders.remove(&connection) {
                                tracing::debug!(%label, connection, "released a session hold");
                                if holders.is_empty() {
                                    *state = Occupancy::Grace(now.checked_add(policy.grace));
                                }
                            }
                        }
                        Occupancy::Cleaning(waiting) => {
                            if waiting.remove(&connection).is_some() {
                                tracing::debug!(%label, connection, "cancelled a pending session hold");
                            }
                        }
                        _ => (),
                    });
                }
            },
            Some((label, result)) = removals.next() => {
                free = Instant::now();
                match (leases.remove(&label), result) {
                    (Some(Occupancy::Cleaning(waiting)), Ok(())) if !waiting.is_empty() => {
                        leases.insert(label.clone(), Occupancy::Held(admitted(&label, waiting)));
                    }
                    (state, Err(error)) => {
                        if let Some(Occupancy::Cleaning(waiting)) = state {
                            let message = format!("could not clean session `{label}`: {error}");
                            waiting.into_values().for_each(|reply| drop(reply.send(Err(ErrorObject::owned(ErrorCode::InternalError.code(), &message, None::<()>)))));
                        }
                        leases.insert(label, Occupancy::Failed);
                    }
                    (_, Ok(())) => (),
                }
            }
            Some(()) = OptionFuture::from(wake.map(sleep_until)) => {
                let now = Instant::now();
                removals.extend(leases.iter_mut().filter_map(|(label, state)| match state {
                    Occupancy::Grace(Some(at)) if *at <= now => {
                        *state = Occupancy::Cleaning(BTreeMap::new());
                        Some(remove(label.clone()))
                    }
                    _ => None,
                }));
                exiting = quiet.then(|| Box::pin(idle()));
            }
            Some(()) = connections.next() => (),
            Some(taken) = OptionFuture::from(exiting.as_mut()) => break taken,
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    let connection = Connection { id: next_connection, events: &events };
                    next_connection += 1;
                    connections.push(async move {
                        let id = connection.id;
                        if let Err(error) = connection.run(socket).await {
                            tracing::warn!(connection = id, %error, "session connection failed");
                        }
                    });
                }
                Err(error) => break Err(error.into()),
            }
        }
    };
    drop((listener, connections, exiting));
    removals.for_each(async |_| ()).await;
    outcome
}

fn admitted(label: &Label, waiting: impl IntoIterator<Item = (usize, oneshot::Sender<Result<(), ErrorObjectOwned>>)>) -> BTreeSet<usize> {
    waiting.into_iter().map(|(connection, reply)| {
        tracing::info!(%label, connection, "held");
        drop(reply.send(Ok(())));
        connection
    }).collect()
}
