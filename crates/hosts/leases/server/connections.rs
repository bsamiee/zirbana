use core::future::ready;
use core::num::NonZero;
use core::task::Poll;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, TryStreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, oneshot};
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
    frame_limit: NonZero<usize>,
    max_pending: NonZero<usize>,
    running: Mutex<BTreeMap<Id<'static>, CancellationToken>>,
    outlives_input: bool,
}

impl Requests {
    pub(super) fn new(frame_limit: NonZero<usize>, max_pending: NonZero<usize>, outlives_input: bool) -> Self {
        Self { closed: CancellationToken::new(), frame_limit, max_pending, running: Mutex::default(), outlives_input }
    }

    pub(super) async fn serve(
        &self,
        stream: impl AsyncRead + AsyncWrite,
        greeting: Option<&LeaseKey>,
        mut call: impl FnMut(Method, Option<&RawValue>, Call) -> Result<(), ErrorObjectOwned>,
    ) -> Result<(), LeaseError> {
        let (sink, lines) = Framed::new(stream, Frame::new(self.frame_limit)).split();
        let ended = stream::poll_fn(|_| {
            if !self.outlives_input {
                self.closed.cancel();
            }
            Poll::Ready(None)
        });
        let mut admit = |line: Result<String, LeaseError>| {
            let mut running = self.running.lock();
            match protocol::incoming(&line) {
                Err((id, refused)) => Some((if running.contains_key(&id) { Id::Null } else { id }, Err(refused))),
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
                    let (id, cancelled, (answer, answered)) = (id.into_owned(), self.closed.child_token(), oneshot::channel());
                    let asked = Call { cancelled: cancelled.clone(), answer };
                    let accepted = method.parse().map_err(|_| ErrorCode::MethodNotFound.into()).and_then(|method| call(method, params, asked));
                    let accepted = accepted.inspect(|()| drop(running.insert(id.clone(), cancelled.clone())));
                    Some((id, accepted.map(|()| (answered, cancelled))))
                }
            }
        };
        let answers = lines
            .chain(ended)
            .try_filter_map(|line| ready(Ok(admit(line))))
            .map_ok(async move |(id, accepted)| {
                let answer = match accepted {
                    Ok((answered, cancelled)) => {
                        let answer = tokio::select! {
                            biased;
                            answer = answered => answer.unwrap_or_else(|_| Err(protocol::cancelled())),
                            () = cancelled.cancelled() => Err(protocol::cancelled()),
                        };
                        self.running.lock().remove(&id);
                        answer
                    }
                    Err(refused) => Err(refused),
                };
                protocol::response(&id, answer, self.frame_limit)
            })
            .try_buffer_unordered(self.max_pending.get());
        let greeting = greeting.map(|key| protocol::response(&Id::Number(0), Ok(key.clone()), self.frame_limit));
        match stream::iter(greeting).chain(answers).forward(sink).await {
            Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
            served => served,
        }
    }
}

pub(super) struct Call {
    pub(super) cancelled: CancellationToken,
    answer: oneshot::Sender<Result<Box<RawValue>, ErrorObjectOwned>>,
}

impl Call {
    pub(super) fn is_waiting(&self) -> bool { !self.answer.is_closed() }

    pub(super) fn answer(self, reply: Result<&impl Serialize, ErrorObjectOwned>) { drop(self.answer.send(reply.and_then(|value| to_raw_value(value).map_err(protocol::internal)))) }
}

#[derive(serde::Deserialize)]
struct Cancel<'line> {
    #[serde(borrow)]
    id: Id<'line>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve<C: core::error::Error>(connection: usize, stream: impl AsyncRead + AsyncWrite, leases: &Mutex<SharedLeases<C>>, changed: &Notify, policy: Policy) -> Result<(), LeaseError> {
    let (requests, asked) = (Requests::new(policy.frame_limit, policy.max_pending, false), CancellationToken::new());
    let mut stream = TimeoutStream::new(stream);
    stream.set_write_timeout(policy.write_timeout);
    let serving = requests.serve(stream, None, |method, params, call| {
        leases.lock().call(connection, method, params, call)?;
        changed.notify_one();
        if method == Method::Hold {
            asked.cancel();
        }
        Ok(())
    });
    let limit = policy.connection_timeout.unwrap_or(Duration::MAX);
    tokio::select! {
        biased;
        served = serving => served,
        Err(_) = timeout(limit, asked.cancelled()) => Err(LeaseError::Timeout { operation: "asking for a connection's first hold", limit }),
    }
}
