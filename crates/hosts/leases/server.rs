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

    fn lend(&self, request: Self::Request, departed: CancellationToken) -> impl Future<Output = Result<(impl Resource<Error = Self::Error>, impl Serialize), Self::Error>>;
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
    fn release(&mut self) -> impl Future<Output = Result<(), Self::Error>>;
}

impl<E, End: AsyncFnMut() -> Result<(), E>> Resource for End {
    type Action = !;
    type Error = E;

    async fn perform(&mut self, action: !) -> Result<(), E> { match action {} }
    async fn release(&mut self) -> Result<(), E> { self().await }
}

struct Reply {
    id: Id<'static>,
    lines: UnboundedSender<String>,
}

impl Reply {
    fn send(self, outcome: Result<impl Serialize, Refusal>) {
        let Self { id, lines } = self;
        let line = protocol::response(id.clone(), outcome).or_else(|error| protocol::response(id, Err::<(), _>(Refusal::internal(error))));
        line.into_iter().for_each(|line| lines.send(line).unwrap_or_default());
    }

    fn refuse(self, refusal: Refusal) { self.send(Err::<(), _>(refusal)); }
    fn refuse_handle(self) { self.refuse(protocol::invalid("this connection has no such lease", "handle")); }
}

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
                    drop(requests.send(serve(broker, request, handle, reply, commands, departed.token().clone())));
                }
                Ok(Call::Command(handle, command)) => {
                    let unsent = match leases.get(&handle) {
                        Some(lease) => lease.send((command, reply)).err().map(|unsent| unsent.0.1),
                        None => Some(reply),
                    };
                    unsent.into_iter().for_each(Reply::refuse_handle);
                }
                Ok(Call::Status) => reply.send(Ok(broker.status())),
                Err(refusal) => reply.refuse(refusal),
            }
            ready(Ok(()))
        };
        input.take_until(closed).try_for_each(receive).await
    };
    let releasing = UnboundedReceiverStream::new(requested).buffer_unordered(usize::MAX).filter_map(ready).collect::<Vec<_>>();
    let replying = UnboundedReceiverStream::new(replies).map(Ok).forward(output);
    let (read, unreleased, written) = tokio::join!(receiving, releasing, replying);
    let served = match read.and(written).map_err(LeaseError::from) {
        Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
        served => served,
    };
    (served, unreleased)
}

async fn serve<B: Broker>(broker: &B, request: B::Request, handle: Handle, reply: Reply, mut commands: UnboundedReceiver<(Command, Reply)>, departed: CancellationToken) -> Option<B::Error> {
    let leasing = async {
        let (mut resource, values) = match broker.lend(request, departed).await {
            Ok(lent) => lent,
            Err(refused) => {
                reply.refuse(B::refusal(&refused));
                return None;
            }
        };
        reply.send(Ok(Lease { handle, values }));
        loop {
            match commands.recv().await {
                None => break resource.release().await.err(),
                Some((Command::Perform(params), reply)) => {
                    let performing = async {
                        let Performance { handle: IgnoredAny, action } = protocol::decode(&params)?;
                        resource.perform(action).await.map_err(|error| B::refusal(&error))
                    };
                    reply.send(performing.await);
                }
                Some((Command::Release, reply)) => match resource.release().await {
                    Ok(()) => {
                        reply.send(Ok(()));
                        break None;
                    }
                    Err(error) => reply.refuse(B::refusal(&error)),
                },
            }
        }
    };
    let unreleased = leasing.await;
    commands.close();
    while let Some((_, unanswered)) = commands.recv().await {
        unanswered.refuse_handle();
    }
    unreleased
}

// --- [STARTUP]

pub async fn wait_ready(input: impl AsyncRead + Unpin) -> Result<(), LeaseError> {
    let line = FramedRead::new(input, LinesCodec::new()).next().await.ok_or(LeaseError::Closed)??;
    let (_, started) = protocol::outcome::<IgnoredAny>(&line)?;
    started.map(drop)
}

pub fn report(mut output: impl Write, started: Result<(), Refusal>) -> Result<(), LeaseError> {
    let line = protocol::response(Id::Null, started).map_err(LeaseError::Encode)?;
    writeln!(output, "{line}")?;
    Ok(output.flush()?)
}
