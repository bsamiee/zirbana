use core::{future::ready, mem::DropGuard, num::NonZero, task::Poll, time::Duration};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::ErrorKind,
    sync::nonpoison::Mutex,
};

use futures::{StreamExt, TryStreamExt, stream};
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use tokio_io_timeout::TimeoutStream;
use tokio_util::{codec::Framed, sync::CancellationToken};

use super::{Policy, shared::SharedLeases};
use crate::protocol::{self, Frame, Incoming, Method};
use crate::{Handle, LeaseError, LeaseKey};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Connection {
    pub(super) closed: CancellationToken,
    grants: Mutex<BTreeMap<Id<'static>, (Handle, CancellationToken)>>,
    frame_limit: NonZero<usize>,
    max_pending: NonZero<usize>,
}

impl Connection {
    pub(super) fn new(frame_limit: NonZero<usize>, max_pending: NonZero<usize>) -> Self { Self { closed: CancellationToken::new(), grants: Mutex::new(BTreeMap::new()), frame_limit, max_pending } }

    pub(super) fn granted<'server>(&'server self, call: &Responder, handle: Handle) -> impl Drop + use<'server> {
        self.grants.lock().insert(call.id.clone(), (handle, call.cancelled.clone()));
        DropGuard::new(call.id.clone(), move |id| match self.grants.lock().entry(id) {
            Entry::Occupied(grant) if grant.get().0 == handle => drop(grant.remove()),
            _ => (),
        })
    }

    pub(super) async fn serve(
        &self,
        stream: impl AsyncRead + AsyncWrite,
        greeting: Option<&LeaseKey>,
        mut dispatch: impl FnMut(Method, Option<&RawValue>, Responder) -> Result<(), ErrorObjectOwned>,
    ) -> Result<(), LeaseError> {
        let (sink, lines) = Framed::new(stream, Frame::new(self.frame_limit)).split();
        let pending = &Mutex::new(BTreeMap::<Id<'static>, CancellationToken>::new());
        let ended = stream::poll_fn(|_| {
            pending.lock().values().for_each(CancellationToken::cancel);
            Poll::Ready(None)
        });
        let mut receive = |line: Result<String, LeaseError>| {
            let mut requests = pending.lock();
            let call = protocol::incoming(&line).map(|Incoming { id, method, params, .. }| (id.map(Id::into_owned), method, params));
            match call {
                Err((id, refused)) => Some((if requests.contains_key(&id) { Id::Null } else { id }, Err(refused))),
                Ok((None, method, params)) => {
                    (method.parse() == Ok(Method::Cancel)).then_some(())?;
                    let id = protocol::fields::<Cancel<'_>>(params).ok()?.id.into_owned();
                    match requests.get(&id) {
                        Some(request) => request.cancel(),
                        None => self.grants.lock().get(&id)?.1.cancel(),
                    }
                    None
                }
                Ok((Some(id), ..)) if id == Id::Null || requests.contains_key(&id) => Some((Id::Null, Err(ErrorCode::InvalidRequest.into()))),
                Ok((Some(id), ..)) if requests.len() >= self.max_pending.get() && requests.values().all(|request| !request.is_cancelled()) => Some((id, Err(ErrorCode::ServerIsBusy.into()))),
                Ok((Some(id), method, params)) => {
                    self.grants.lock().remove(&id);
                    let (cancelled, (answer, answered)) = (self.closed.child_token(), oneshot::channel());
                    let responder = Responder { id: id.clone(), limit: self.frame_limit, cancelled: cancelled.clone(), answer };
                    let dispatched = method.parse().map_err(|_| ErrorCode::MethodNotFound.into()).and_then(|method| dispatch(method, params, responder));
                    let dispatched = dispatched.inspect(|()| drop(requests.insert(id.clone(), cancelled.clone())));
                    Some((id, dispatched.map(|()| (answered, cancelled))))
                }
            }
        };
        let answers = lines
            .chain(ended)
            .try_filter_map(|line| ready(Ok(receive(line))))
            .map_ok(|(id, dispatched)| self.respond(pending, id, dispatched, greeting.is_some()))
            .try_buffer_unordered(self.max_pending.get().saturating_add(1));
        let greeting = greeting.map(|key| protocol::response(&Id::Number(0), protocol::success(&Id::Number(0), key, self.frame_limit), self.frame_limit));
        match stream::iter(greeting).chain(answers).forward(sink).await {
            Err(LeaseError::Io(source)) if matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => Ok(()),
            served => served,
        }
    }

    async fn respond(
        &self,
        pending: &Mutex<BTreeMap<Id<'static>, CancellationToken>>,
        id: Id<'static>,
        dispatched: Result<(oneshot::Receiver<Result<String, ErrorObjectOwned>>, CancellationToken), ErrorObjectOwned>,
        exclusive: bool,
    ) -> Result<String, LeaseError> {
        let answer = match dispatched {
            Ok((answered, cancelled)) => {
                let answer = tokio::select! {
                    biased;
                    answer = answered => answer.unwrap_or_else(|_| Err(protocol::cancelled())),
                    () = cancelled.cancelled() => Err(protocol::cancelled()),
                };
                pending.lock().remove(&id);
                match answer {
                    Ok(_) if cancelled.is_cancelled() && exclusive => Err(protocol::cancelled()),
                    answer => answer,
                }
            }
            Err(refused) => Err(refused),
        };
        protocol::response(&id, answer, self.frame_limit)
    }
}

pub(super) struct Responder {
    id: Id<'static>,
    limit: NonZero<usize>,
    pub(super) cancelled: CancellationToken,
    answer: oneshot::Sender<Result<String, ErrorObjectOwned>>,
}

impl Responder {
    pub(super) fn is_waiting(&self) -> bool { !self.cancelled.is_cancelled() && !self.answer.is_closed() }

    pub(super) fn answer(self, reply: Result<&impl Serialize, ErrorObjectOwned>) {
        let frame = reply.and_then(|value| protocol::success(&self.id, value, self.limit));
        let refused = frame.is_err();
        (self.answer.send(frame).is_err() || refused).then(|| self.cancelled.cancel());
    }

    pub(super) fn grant(self, key: &LeaseKey) -> bool {
        let cancelled = self.cancelled.clone();
        self.answer(Ok(key));
        !cancelled.is_cancelled()
    }
}

#[derive(serde::Deserialize)]
struct Cancel<'line> {
    #[serde(borrow)]
    id: Id<'line>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve<C: core::error::Error>(connection: usize, stream: impl AsyncRead + AsyncWrite, leases: &Mutex<SharedLeases<C>>, changed: &Notify, policy: Policy) -> Result<(), LeaseError> {
    let (rpc, first_hold) = (Connection::new(policy.frame_limit, policy.max_pending), CancellationToken::new());
    let mut stream = TimeoutStream::new(stream);
    stream.set_write_timeout(policy.write_timeout);
    let serving = rpc.serve(stream, None, |method, params, responder| {
        leases.lock().dispatch(connection, method, params, responder)?;
        changed.notify_one();
        (method == Method::Hold).then(|| first_hold.cancel());
        Ok(())
    });
    let limit = policy.connection_timeout.unwrap_or(Duration::MAX);
    tokio::select! {
        biased;
        served = serving => served,
        Err(_) = timeout(limit, first_hold.cancelled()) => Err(LeaseError::Timeout { operation: "asking for a connection's first hold", limit }),
    }
}
