use core::error::Error;
use core::future::ready;
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};

use futures::{StreamExt, TryStreamExt, stream};
use jsonrpsee_types::Id;
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::codec::{Framed, FramedRead, LinesCodec};
use tokio_util::sync::CancellationToken;

use crate::pool::Drain;
use crate::protocol::{self, Call, Command, Performance};
use crate::{Handle, Lease, LeaseError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Broker {
    type Request: DeserializeOwned;
    type Status: Serialize;
    type Error: Error;

    fn lend(&self, request: Self::Request, offer: Offer<Self::Error>) -> impl Future<Output = Lent<Self::Error>>;

    fn status(&self) -> Self::Status;

    fn pools(&self) -> Vec<&dyn Drain<Self::Error>> { Vec::new() }

    fn drain(&self) -> impl Future<Output = Vec<Self::Error>> { stream::iter(self.pools()).then(Drain::drain).map(stream::iter).flatten().collect() }

    fn refusal(error: &Self::Error) -> Refusal { Refusal::internal(error) }
}

pub trait Resource: Sized {
    type Action: DeserializeOwned;
    type Answer: Serialize = ();
    type Error;

    fn perform(&mut self, action: Self::Action) -> impl Future<Output = Result<Self::Answer, Self::Error>>;

    fn release(self) -> impl Future<Output = Result<(), Unreleased<Self, Self::Error>>>;
}

impl<E, End: AsyncFnOnce() -> Result<(), E>> Resource for End {
    type Action = !;
    type Error = E;

    async fn perform(&mut self, action: !) -> Result<(), E> { match action {} }

    async fn release(self) -> Result<(), Unreleased<Self, E>> { self().await.map_err(|error| Unreleased { left: None, error }) }
}

#[derive(Debug)]
pub struct Unreleased<Resource, Error> {
    pub left: Option<Resource>,
    pub error: Error,
}

// --- [LEASES]

struct Reply {
    id: Id<'static>,
    lines: UnboundedSender<String>,
}

impl Reply {
    fn send(self, outcome: Result<&impl Serialize, Refusal>) {
        let Self { id, lines } = self;
        let line = protocol::response(id.clone(), outcome).or_else(|error| protocol::response(id, Err::<&(), _>(Refusal::internal(error))));
        line.into_iter().for_each(|line| lines.send(line).unwrap_or_default());
    }

    fn refuse(self, refusal: Refusal) { self.send(Err::<&(), _>(refusal)); }

    fn refuse_handle(self) { self.refuse(protocol::invalid("this connection has no such lease", "handle")); }
}

#[derive(derive_more::Debug)]
#[debug("Offer({handle})")]
#[must_use = "its caller waits until something is lent or refused"]
pub struct Offer<E> {
    handle: Handle,
    reply: Reply,
    commands: UnboundedReceiver<(Command, Reply)>,
    departed: CancellationToken,
    refusal: fn(&E) -> Refusal,
}

impl<E> Offer<E> {
    pub fn departed(&self) -> CancellationToken { self.departed.clone() }

    pub async fn lend<R: Resource<Error = E>, V: Serialize>(self, acquiring: impl Future<Output = Result<(R, V), E>>) -> Lent<E> {
        let Self { handle, reply, mut commands, refusal, .. } = self;
        let leasing = async {
            let mut resource = match acquiring.await {
                Ok((resource, values)) => {
                    reply.send(Ok(&Lease { handle, values }));
                    resource
                }
                Err(refused) => {
                    reply.refuse(refusal(&refused));
                    return None;
                }
            };
            loop {
                resource = match commands.recv().await {
                    None => break resource.release().await.err().map(|unreleased| unreleased.error),
                    Some((Command::Perform(params), reply)) => {
                        let performing = async {
                            let Performance { handle: IgnoredAny, action } = protocol::decode(&params)?;
                            resource.perform(action).await.map_err(|error| refusal(&error))
                        };
                        let performed = performing.await;
                        reply.send(performed.as_ref().map_err(Refusal::clone));
                        resource
                    }
                    Some((Command::Release, reply)) => match resource.release().await {
                        Ok(()) => {
                            reply.send(Ok(&()));
                            break None;
                        }
                        Err(Unreleased { left, error }) => {
                            reply.refuse(refusal(&error));
                            left?
                        }
                    },
                };
            }
        };
        let unreleased = leasing.await;
        commands.close();
        while let Some((_, unanswered)) = commands.recv().await {
            unanswered.refuse_handle();
        }
        Lent(unreleased)
    }
}

#[derive(Debug)]
pub struct Lent<E>(Option<E>);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVING]

pub async fn answer<B: Broker>(transport: impl AsyncRead + AsyncWrite, broker: &B, closed: impl Future) -> (Result<(), LeaseError>, Vec<B::Error>) {
    let (output, input) = Framed::new(transport, LinesCodec::new()).split::<String>();
    let ((lines, replies), (requests, requested)) = (unbounded_channel(), unbounded_channel());
    let receiving = async move {
        let (departed, mut leases) = (CancellationToken::new().drop_guard(), BTreeMap::<Handle, UnboundedSender<_>>::new());
        let receive = |line: String| {
            let (id, call) = Call::decode(&line);
            let reply = Reply { id, lines: lines.clone() };
            match call {
                Ok(Call::Acquire(request)) => {
                    let (handle, (lease, commands)) = (Handle::next(), unbounded_channel());
                    leases.retain(|_, lease| !lease.is_closed());
                    leases.insert(handle.clone(), lease);
                    drop(requests.send((request, Offer { handle, reply, commands, departed: departed.token().clone(), refusal: B::refusal })));
                }
                Ok(Call::Command(handle, command)) => {
                    let unsent = match leases.get(&handle) {
                        Some(lease) => lease.send((command, reply)).err().map(|unsent| unsent.0.1),
                        None => Some(reply),
                    };
                    unsent.into_iter().for_each(Reply::refuse_handle);
                }
                Ok(Call::Status) => reply.send(Ok(&broker.status())),
                Err(refusal) => reply.refuse(refusal),
            }
            ready(Ok(()))
        };
        input.take_until(closed).try_for_each(receive).await
    };
    let lending = UnboundedReceiverStream::new(requested).map(|(request, offer)| broker.lend(request, offer)).buffer_unordered(usize::MAX);
    let leasing = lending.filter_map(|Lent(unreleased)| ready(unreleased)).collect::<Vec<_>>();
    let replying = UnboundedReceiverStream::new(replies).map(Ok).forward(output);
    let (read, unreleased, written) = tokio::join!(receiving, leasing, replying);
    let served = match read.and(written).map_err(LeaseError::from) {
        Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
        served => served,
    };
    (served, unreleased)
}

// --- [STARTUP]

pub(crate) fn report(mut output: impl Write, started: Result<&(), Refusal>) -> Result<(), LeaseError> {
    let line = protocol::response(Id::Null, started).map_err(LeaseError::Encode)?;
    writeln!(output, "{line}")?;
    Ok(output.flush()?)
}

pub fn report_failure(output: impl Write, refusal: Refusal) -> Result<(), LeaseError> { report(output, Err(refusal)) }

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let line = FramedRead::new(input, LinesCodec::new()).next().await.ok_or(LeaseError::Closed)??;
    let (_, started) = protocol::outcome::<IgnoredAny>(&line)?;
    started.map(drop)
}
