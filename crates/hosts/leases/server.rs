use core::error::Error;
use core::future::ready;
use core::ops::ControlFlow;
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};

use futures::{StreamExt, TryStreamExt};
use jsonrpsee_types::Id;
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::codec::{Framed, FramedRead, LinesCodec};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::pool::Drain;
use crate::protocol::{self, Call, Performance, Release};
use crate::{Handle, Lease, LeaseError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Broker {
    type Request: DeserializeOwned;
    type Resource;
    type Values: Serialize;
    type Action: DeserializeOwned;
    type Status: Serialize;
    type Error: Error;

    fn acquire(&self, request: Self::Request, departed: CancellationToken) -> impl Future<Output = Result<(Self::Resource, Self::Values), Self::Error>>;

    fn perform(&self, resource: &mut Self::Resource, action: Self::Action) -> impl Future<Output = Result<(), Self::Error>>;

    fn release(&self, resource: Self::Resource) -> impl Future<Output = Result<(), Unreleased<Self::Resource, Self::Error>>>;

    fn status(&self) -> Self::Status;

    fn pools(&self) -> Vec<&dyn Drain<Self::Error>> { Vec::new() }

    fn refusal(error: &Self::Error) -> Refusal { Refusal::internal(error) }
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

enum Command<A> {
    Perform(A),
    Release,
}

enum State<B: Broker> {
    Requested { handle: Handle, request: B::Request, reply: Reply },
    Held(B::Resource),
    Performing { resource: B::Resource, action: B::Action, reply: Reply },
    Releasing { resource: B::Resource, reply: Option<Reply> },
}

impl<B: Broker> State<B> {
    fn commanded(resource: B::Resource, command: Option<(Command<B::Action>, Reply)>) -> Self {
        match command {
            Some((Command::Perform(action), reply)) => Self::Performing { resource, action, reply },
            Some((Command::Release, reply)) => Self::Releasing { resource, reply: Some(reply) },
            None => Self::Releasing { resource, reply: None },
        }
    }

    async fn next(self, broker: &B, commands: &mut UnboundedReceiver<(Command<B::Action>, Reply)>, departed: &CancellationToken) -> ControlFlow<Option<B::Error>, Self> {
        match self {
            Self::Requested { handle, request, reply } => match broker.acquire(request, departed.clone()).await {
                Ok((resource, values)) => {
                    reply.send(Ok(&Lease { handle, values }));
                    ControlFlow::Continue(Self::Held(resource))
                }
                Err(refused) => {
                    reply.refuse(B::refusal(&refused));
                    ControlFlow::Break(None)
                }
            },
            Self::Held(resource) => ControlFlow::Continue(Self::commanded(resource, commands.recv().await)),
            Self::Performing { mut resource, action, reply } => {
                reply.send(broker.perform(&mut resource, action).await.as_ref().map_err(B::refusal));
                ControlFlow::Continue(Self::Held(resource))
            }
            Self::Releasing { resource, reply } => match (broker.release(resource).await, reply) {
                (released, None) => ControlFlow::Break(released.err().map(|unreleased| unreleased.error)),
                (Ok(()), Some(reply)) => {
                    reply.send(Ok(&()));
                    ControlFlow::Break(None)
                }
                (Err(Unreleased { left, error }), Some(reply)) => {
                    reply.refuse(B::refusal(&error));
                    left.map_or(ControlFlow::Break(None), |left| ControlFlow::Continue(Self::Held(left)))
                }
            },
        }
    }
}

struct Acquisition<B: Broker> {
    requested: State<B>,
    commands: UnboundedReceiver<(Command<B::Action>, Reply)>,
    departed: CancellationToken,
}

impl<B: Broker> Acquisition<B> {
    async fn serve(self, broker: &B) -> Option<B::Error> {
        let Self { requested: mut state, mut commands, departed } = self;
        let unreleased = loop {
            match state.next(broker, &mut commands, &departed).await {
                ControlFlow::Continue(next) => state = next,
                ControlFlow::Break(unreleased) => break unreleased,
            }
        };
        commands.close();
        while let Some((_, unanswered)) = commands.recv().await {
            unanswered.refuse_handle();
        }
        unreleased
    }
}

// --- [CONNECTIONS]

struct Connection<'broker, B: Broker> {
    broker: &'broker B,
    lines: UnboundedSender<String>,
    acquisitions: UnboundedSender<Acquisition<B>>,
    leases: BTreeMap<Handle, UnboundedSender<(Command<B::Action>, Reply)>>,
    departed: DropGuard,
}

impl<B: Broker> Connection<'_, B> {
    fn receive(&mut self, line: &str) {
        let (id, call) = Call::decode(line);
        let reply = Reply { id, lines: self.lines.clone() };
        match call {
            Ok(Call::Acquire(request)) => self.acquire(request, reply),
            Ok(Call::Perform(Performance { handle, action })) => self.command(&handle, Command::Perform(action), reply),
            Ok(Call::Release(Release { handle })) => self.command(&handle, Command::Release, reply),
            Ok(Call::Status) => reply.send(Ok(&self.broker.status())),
            Err(refusal) => reply.refuse(refusal),
        }
    }

    fn acquire(&mut self, request: B::Request, reply: Reply) {
        let (handle, (lease, commands)) = (Handle::next(), mpsc::unbounded_channel());
        self.leases.retain(|_, lease| !lease.is_closed());
        self.leases.insert(handle.clone(), lease);
        drop(self.acquisitions.send(Acquisition { requested: State::Requested { handle, request, reply }, commands, departed: self.departed.token().clone() }));
    }

    fn command(&self, handle: &Handle, command: Command<B::Action>, reply: Reply) {
        let left = match self.leases.get(handle) {
            Some(lease) => lease.send((command, reply)).err().map(|unsent| unsent.0.1),
            None => Some(reply),
        };
        left.into_iter().for_each(Reply::refuse_handle);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVING]

pub async fn answer<B: Broker>(stream: impl AsyncRead + AsyncWrite, broker: &B, closed: impl Future) -> (Result<(), LeaseError>, Vec<B::Error>) {
    let (output, input) = Framed::new(stream, LinesCodec::new()).split::<String>();
    let ((lines, replies), (acquisitions, acquiring)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel::<Acquisition<B>>());
    let receiving = async move {
        let mut connection = Connection { broker, lines, acquisitions, leases: BTreeMap::new(), departed: CancellationToken::new().drop_guard() };
        input
            .take_until(closed)
            .try_for_each(|line| {
                connection.receive(&line);
                ready(Ok(()))
            })
            .await
    };
    let leasing = UnboundedReceiverStream::new(acquiring).map(|acquisition| acquisition.serve(broker)).buffer_unordered(usize::MAX).filter_map(ready).collect::<Vec<_>>();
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
