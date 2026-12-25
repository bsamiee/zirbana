use core::future::ready;
use core::num::NonZero;
use core::task::Poll;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::nonpoison::Mutex;

use futures::{Stream, StreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use tokio_io_timeout::TimeoutStream;
use tokio_util::codec::Framed;
use tokio_util::sync::CancellationToken;

use super::Policy;
use super::shared::SharedLeases;
use crate::LeaseError;
use crate::protocol::{self, Frame, Incoming, Method};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Requests {
    pub(super) closed: CancellationToken,
    running: Mutex<BTreeMap<Id<'static>, CancellationToken>>,
}

impl Requests {
    pub(super) fn answers<F: Future<Output = Result<String, ErrorObjectOwned>>>(
        &self,
        lines: impl Stream<Item = Result<Result<String, LeaseError>, LeaseError>>,
        (limit, pending): (NonZero<usize>, usize),
        mut call: impl FnMut(Method, Option<&RawValue>, &Id<'static>, CancellationToken) -> Result<F, ErrorObjectOwned>,
    ) -> impl Stream<Item = Result<String, LeaseError>> {
        let mut admit = move |line: Result<String, LeaseError>| {
            let mut running = self.running.lock();
            match protocol::incoming(&line) {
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
                    let accepted = method.parse().map_err(|_| ErrorCode::MethodNotFound.into()).and_then(|method| call(method, params, &id, cancelled.clone()));
                    let accepted = accepted.inspect(|_| drop(running.insert(id.clone(), cancelled)));
                    Some((id, accepted))
                }
            }
        };
        let withdrawn = stream::poll_fn(|_| {
            self.running.lock().values().for_each(CancellationToken::cancel);
            Poll::Ready(None)
        });
        lines
            .chain(withdrawn)
            .take_until(self.closed.cancelled())
            .filter_map(move |line| ready(line.map(&mut admit).transpose()))
            .map(async move |admitted| {
                let (id, accepted) = admitted?;
                let answer = match accepted {
                    Ok(answering) => {
                        let answer = answering.await;
                        self.running.lock().remove(&id);
                        answer
                    }
                    Err(refused) => Err(refused),
                };
                Ok((id, answer))
            })
            .buffer_unordered(pending)
            .map(move |answered: Result<_, LeaseError>| answered.and_then(|(id, answer)| protocol::response(&id, answer, limit)))
    }
}

#[derive(serde::Deserialize)]
struct Cancel<'line> {
    #[serde(borrow)]
    id: Id<'line>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn framed<T: AsyncRead + AsyncWrite>(stream: T, limit: NonZero<usize>, write_timeout: Option<Duration>) -> Framed<TimeoutStream<T>, Frame> {
    let mut stream = TimeoutStream::new(stream);
    stream.set_write_timeout(write_timeout);
    Framed::new(stream, Frame::new(limit))
}

pub(super) fn disconnected(served: Result<(), LeaseError>) -> Result<(), LeaseError> {
    match served {
        Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
        served => served,
    }
}

pub(super) async fn serve(connection: usize, stream: impl AsyncRead + AsyncWrite, leases: &Mutex<SharedLeases>, changed: &Notify, policy: Policy) -> Result<(), LeaseError> {
    let (requests, asked) = (Requests::default(), CancellationToken::new());
    let (sink, lines) = framed(stream, policy.frame_limit, policy.write_timeout).split();
    let answers = requests.answers(lines, (policy.frame_limit, policy.max_pending.get()), |method, params, id, cancelled| {
        let ((answer, answered), id) = (oneshot::channel(), id.clone());
        leases.lock().call(connection, method, params, answer)?;
        changed.notify_one();
        if method == Method::Hold {
            asked.cancel();
        }
        Ok(async move {
            let reply = tokio::select! {
                biased;
                reply = answered => reply.map_err(protocol::internal).flatten(),
                () = cancelled.cancelled() => Err(protocol::cancelled()),
            };
            protocol::success(&id, &reply?, policy.frame_limit)
        })
    });
    let limit = policy.connection_timeout.unwrap_or(Duration::MAX);
    tokio::select! {
        biased;
        served = answers.forward(sink) => disconnected(served),
        Err(_) = timeout(limit, asked.cancelled()) => Err(LeaseError::Timeout { operation: "asking for a connection's first hold", limit }),
    }
}
