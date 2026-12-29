use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{ErrorKind, Write};

use futures::{StreamExt, TryStreamExt};
use jsonrpsee_types::{ErrorObjectOwned, Id};
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::codec::{Framed, FramedRead, LinesCodec};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::protocol::{self, Call, Performance, Release};
use crate::{Handle, Lease, LeaseError};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Broker {
    type Request: DeserializeOwned;
    type Resource;
    type Values: Serialize;
    type Action: DeserializeOwned;
    type Status: Serialize;
    type Error: Error;

    fn acquire(&self, request: Self::Request, departed: impl Future<Output = ()>) -> impl Future<Output = Result<(Self::Resource, Self::Values), Self::Error>>;

    fn perform(&self, resource: &mut Self::Resource, action: Self::Action) -> impl Future<Output = Result<(), Self::Error>>;

    fn release(&self, resource: &mut Self::Resource) -> impl Future<Output = Result<(), Self::Error>>;

    fn status(&self) -> Self::Status;

    fn is_settled(&self) -> bool { true }
}

// --- [CONNECTIONS]

struct Reply {
    id: Id<'static>,
    lines: UnboundedSender<String>,
}

impl Reply {
    fn send(self, outcome: Result<&impl Serialize, ErrorObjectOwned>) {
        let Self { id, lines } = self;
        let line = protocol::response(id.clone(), outcome).or_else(|error| protocol::response(id, Err::<&(), _>(protocol::failure(error))));
        line.into_iter().for_each(|line| lines.send(line).unwrap_or_default());
    }

    fn settle(self, outcome: &Result<impl Serialize, impl Error>) { self.send(outcome.as_ref().map_err(|error| protocol::failure(Report::new(error)))); }

    fn refuse(self) { self.send(Err::<&(), _>(protocol::invalid("this connection has no such lease", "handle"))); }
}

enum Command<A> {
    Perform(A),
    Release,
}

struct Acquisition<B: Broker> {
    handle: Handle,
    request: B::Request,
    reply: Reply,
    commands: UnboundedReceiver<(Command<B::Action>, Reply)>,
    departed: CancellationToken,
}

impl<B: Broker> Acquisition<B> {
    async fn serve(self, broker: &B) -> Option<B::Error> {
        let Self { handle, request, reply, mut commands, departed } = self;
        let unreleased = match broker.acquire(request, departed.cancelled()).await {
            Ok((resource, values)) => {
                reply.send(Ok(&Lease { handle, values }));
                Self::hold(broker, resource, &mut commands).await
            }
            Err(error) => {
                reply.settle(&Err::<(), _>(error));
                None
            }
        };
        commands.close();
        while let Some((_, unanswered)) = commands.recv().await {
            unanswered.refuse();
        }
        unreleased
    }

    async fn hold(broker: &B, mut resource: B::Resource, commands: &mut UnboundedReceiver<(Command<B::Action>, Reply)>) -> Option<B::Error> {
        while let Some((command, reply)) = commands.recv().await {
            match command {
                Command::Perform(action) => reply.settle(&broker.perform(&mut resource, action).await),
                Command::Release => {
                    let released = broker.release(&mut resource).await;
                    reply.settle(&released);
                    if released.is_ok() {
                        return None;
                    }
                }
            }
        }
        broker.release(&mut resource).await.err()
    }
}

struct Connection<'broker, B: Broker> {
    broker: &'broker B,
    lines: UnboundedSender<String>,
    acquisitions: UnboundedSender<Acquisition<B>>,
    next: NonZero<u64>,
    leases: BTreeMap<Handle, UnboundedSender<(Command<B::Action>, Reply)>>,
    departed: DropGuard,
}

impl<B: Broker> Connection<'_, B> {
    fn receive(&mut self, line: &str) {
        let (id, call) = Call::decode(line);
        let reply = Reply { id, lines: self.lines.clone() };
        match call {
            Ok(Call::Acquire(request)) => self.acquire(request, reply),
            Ok(Call::Perform(Performance { handle, action })) => self.command(handle, Command::Perform(action), reply),
            Ok(Call::Release(Release { handle })) => self.command(handle, Command::Release, reply),
            Ok(Call::Status) => reply.send(Ok(&self.broker.status())),
            Err(refusal) => reply.send(Err::<&(), _>(refusal)),
        }
    }

    fn acquire(&mut self, request: B::Request, reply: Reply) {
        let (handle, (lease, commands)) = (Handle(self.next), mpsc::unbounded_channel());
        self.next = self.next.saturating_add(1);
        self.leases.retain(|_, held| !held.is_closed());
        self.leases.insert(handle, lease);
        drop(self.acquisitions.send(Acquisition { handle, request, reply, commands, departed: self.departed.token().clone() }));
    }

    fn command(&self, handle: Handle, command: Command<B::Action>, reply: Reply) {
        let left = match self.leases.get(&handle) {
            Some(lease) => lease.send((command, reply)).err().map(|unsent| unsent.0.1),
            None => Some(reply),
        };
        left.into_iter().for_each(Reply::refuse);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVING]

pub async fn answer<B: Broker>(stream: impl AsyncRead + AsyncWrite, broker: &B, closed: impl Future) -> (Result<(), LeaseError>, Vec<B::Error>) {
    let (output, input) = Framed::new(stream, LinesCodec::new()).split::<String>();
    let ((lines, replies), (acquisitions, acquiring)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel::<Acquisition<B>>());
    let receiving = async move {
        let mut connection = Connection { broker, lines, acquisitions, next: NonZero::<u64>::MIN, leases: BTreeMap::new(), departed: CancellationToken::new().drop_guard() };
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

pub fn report_ready(mut output: impl Write, started: Result<(), &dyn Error>) -> Result<(), LeaseError> {
    let line = protocol::response(Id::Null, started.as_ref().map_err(|error| protocol::failure(Report::new(*error)))).map_err(LeaseError::Encode)?;
    writeln!(output, "{line}")?;
    Ok(output.flush()?)
}

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let line = FramedRead::new(input, LinesCodec::new()).next().await.ok_or(LeaseError::Closed)??;
    let (_, started) = protocol::outcome::<IgnoredAny>(&line)?;
    started.map(drop)
}
