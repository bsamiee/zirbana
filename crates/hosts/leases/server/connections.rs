use core::future::ready;
use core::num::NonZero;
use core::task::Poll;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::nonpoison::Mutex;

use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, Semaphore, oneshot};
use tokio::time::timeout;
use tokio_io_timeout::TimeoutStream;
use tokio_util::codec::Framed;
use tokio_util::sync::CancellationToken;

use super::Policy;
use super::shared::SharedLeases;
use crate::protocol::{self, Frame, Incoming, Method};
use crate::{LeaseError, LeaseKey};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Requests {
    pub(super) closed: CancellationToken,
    limit: NonZero<usize>,
    room: u32,
    unanswered: Semaphore,
    running: Mutex<BTreeMap<Id<'static>, CancellationToken>>,
    outlives_input: bool,
}

impl Requests {
    pub(super) fn new(limit: NonZero<usize>, max_pending: NonZero<usize>, outlives_input: bool) -> Self {
        let room = u32::try_from(limit.saturating_mul(max_pending).get()).unwrap_or(u32::MAX);
        Self { closed: CancellationToken::new(), limit, room, unanswered: Semaphore::new(room as usize), running: Mutex::default(), outlives_input }
    }

    pub(super) async fn serve<F: Future<Output = Result<String, ErrorObjectOwned>>>(
        &self,
        stream: impl AsyncRead + AsyncWrite,
        write_timeout: Option<Duration>,
        greeting: Option<&LeaseKey>,
        mut call: impl FnMut(Method, Option<&RawValue>, Call) -> Result<F, ErrorObjectOwned>,
    ) -> Result<(), LeaseError> {
        let mut stream = TimeoutStream::new(stream);
        stream.set_write_timeout(write_timeout);
        let (sink, lines) = Framed::new(stream, Frame::new(self.limit)).split();
        let ended = stream::poll_fn(|_| {
            if !self.outlives_input {
                self.closed.cancel();
            }
            Poll::Ready(None)
        });
        let answers = lines
            .chain(ended)
            .try_filter_map(move |line| {
                let length = line.as_ref().map_or(0, String::len);
                ready(Ok(self.admit(&line, &mut call).map(|(id, accepted)| (id, accepted, length))))
            })
            .and_then(move |(id, accepted, length)| {
                let weight = u32::try_from(length.saturating_add(size_of::<F>())).map_or(self.room, |weight| weight.min(self.room));
                self.unanswered.acquire_many(weight).map(|room| Ok((id, accepted, room)))
            })
            .map_ok(async move |(id, accepted, _room)| {
                let answer = match accepted {
                    Ok(answering) => {
                        let answer = answering.await;
                        self.running.lock().remove(&id);
                        answer
                    }
                    Err(refused) => Err(refused),
                };
                protocol::response(&id, answer, self.limit)
            })
            .try_buffer_unordered(usize::MAX);
        let greeting = greeting.map(|key| protocol::response(&Id::Number(0), protocol::success(&Id::Number(0), key, self.limit), self.limit));
        let served = stream::iter(greeting).chain(answers).forward(sink).await;
        match served {
            Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
            served => served,
        }
    }

    fn admit<F>(&self, line: &Result<String, LeaseError>, call: &mut impl FnMut(Method, Option<&RawValue>, Call) -> Result<F, ErrorObjectOwned>) -> Option<(Id<'static>, Result<F, ErrorObjectOwned>)> {
        let mut running = self.running.lock();
        match protocol::incoming(line) {
            Err((id, refused)) => Some((Some(id).filter(|id| !running.contains_key(id)).unwrap_or(Id::Null), Err(refused))),
            Ok(Incoming { id: None, method, params, .. }) => {
                if method.parse() == Ok(Method::Cancel)
                    && let Ok(Cancel { id }) = protocol::fields(params)
                    && let Some(request) = running.get(&id)
                {
                    request.cancel();
                }
                None
            }
            Ok(Incoming { id: Some(id), .. }) if id == Id::Null || running.contains_key(&id) => Some((Id::Null, Err(ErrorCode::InvalidRequest.into()))),
            Ok(Incoming { id: Some(id), method, params, .. }) => {
                let (id, cancelled) = (id.into_owned(), self.closed.child_token());
                let asked = Call { cancelled: cancelled.clone(), id: id.clone(), limit: self.limit };
                let accepted = method.parse().map_err(|_| ErrorCode::MethodNotFound.into()).and_then(|method| call(method, params, asked));
                let accepted = accepted.inspect(|_| drop(running.insert(id.clone(), cancelled)));
                Some((id, accepted))
            }
        }
    }
}

pub(super) struct Call {
    pub(super) cancelled: CancellationToken,
    id: Id<'static>,
    limit: NonZero<usize>,
}

impl Call {
    pub(super) fn success(&self, value: &impl Serialize) -> Result<String, ErrorObjectOwned> { protocol::success(&self.id, value, self.limit) }
}

#[derive(serde::Deserialize)]
struct Cancel<'line> {
    #[serde(borrow)]
    id: Id<'line>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve<C: core::error::Error>(connection: usize, stream: impl AsyncRead + AsyncWrite, leases: &Mutex<SharedLeases<C>>, changed: &Notify, policy: Policy) -> Result<(), LeaseError> {
    let (requests, asked) = (Requests::new(policy.frame_limit, policy.max_pending, false), CancellationToken::new());
    let serving = requests.serve(stream, policy.write_timeout, None, |method, params, call| {
        let (answer, answered) = oneshot::channel();
        leases.lock().call(connection, method, params, answer)?;
        changed.notify_one();
        if method == Method::Hold {
            asked.cancel();
        }
        Ok(async move {
            let reply = tokio::select! {
                biased;
                reply = answered => reply.map_err(protocol::internal).flatten(),
                () = call.cancelled.cancelled() => Err(protocol::cancelled()),
            };
            call.success(&reply?)
        })
    });
    let limit = policy.connection_timeout.unwrap_or(Duration::MAX);
    tokio::select! {
        biased;
        served = serving => served,
        Err(_) = timeout(limit, asked.cancelled()) => Err(LeaseError::Timeout { operation: "asking for a connection's first hold", limit }),
    }
}
