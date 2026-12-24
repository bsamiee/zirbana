use std::collections::BTreeSet;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use jsonrpsee_types::{ErrorCode, Id};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

use super::Policy;
use super::shared::{Call, Command, Reply};
use crate::LeaseError;
use crate::protocol::{self, Channel, Incoming, Method, Step};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve(connection: usize, stream: impl AsyncRead + AsyncWrite + Unpin, dispatch: &mpsc::UnboundedSender<Call>, policy: Policy) -> (usize, Result<(), LeaseError>) {
    (connection, run(connection, Channel::new(stream, policy.frame_limit, 0), dispatch, policy).await)
}

async fn run(connection: usize, mut channel: Channel<impl AsyncRead + AsyncWrite + Unpin>, dispatch: &mpsc::UnboundedSender<Call>, policy: Policy) -> Result<(), LeaseError> {
    let within = |limit| Instant::now().checked_add(limit);
    let mut pending = FuturesUnordered::new();
    let mut ids = BTreeSet::new();
    let mut unheld = policy.connection_timeout.and_then(within);
    let mut writing = None;
    loop {
        writing = channel.has_output().then(|| writing.or_else(|| policy.write_timeout.and_then(within))).flatten();
        let waits = [(unheld, "the first hold of a connection", policy.connection_timeout), (writing, "writing a lease frame", policy.write_timeout)];
        let deadline = waits.into_iter().filter_map(|(at, operation, limit)| Some((at?, LeaseError::Timeout { operation, limit: limit? }))).min_by_key(|(at, _)| *at);
        tokio::select! {
            step = channel.step(!channel.is_congested()) => match step? {
                Step::Flushed => (),
                Step::Closed => break Ok(()),
                Step::Received(frame) => match protocol::incoming(&frame) {
                    Err((id, refused)) => channel.refuse(&id, &refused)?,
                    Ok(Incoming { id: None, .. }) => (),
                    Ok(Incoming { id: Some(id), .. }) if id == Id::Null || ids.contains(&id) => channel.refuse(&Id::Null, &ErrorCode::InvalidRequest.into())?,
                    Ok(Incoming { id: Some(id), method, params, .. }) => {
                        let command = match method.parse() {
                            _ if pending.len() >= policy.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                            Ok(Method::Hold) => protocol::fields(params).map(Command::Hold),
                            Ok(Method::Renew) => protocol::fields(params).map(Command::Renew),
                            Ok(Method::Release) => protocol::fields(params).map(Command::Release),
                            Ok(Method::Status) => params.is_none().then_some(Command::Status).ok_or_else(|| protocol::invalid(".")),
                            Ok(Method::Ping) => params.is_none().then_some(Command::Ping).ok_or_else(|| protocol::invalid(".")),
                            _ => Err(ErrorCode::MethodNotFound.into()),
                        };
                        match command {
                            Ok(command) => {
                                let (id, (answer, receive)) = (id.into_owned(), oneshot::channel());
                                ids.insert(id.clone());
                                dispatch.send(Call { connection, command, answer }).map_err(|_| LeaseError::Closed)?;
                                pending.push(async move { (id, receive.await) });
                            }
                            Err(refused) => channel.refuse(&id, &refused)?,
                        }
                    }
                },
            },
            Some((id, answered)) = pending.next() => {
                ids.remove(&id);
                match answered.map_err(|_| LeaseError::Closed)? {
                    Ok(reply) => {
                        unheld = unheld.filter(|_| !matches!(reply, Reply::Held(_)));
                        channel.reply(&id, &reply)?;
                    }
                    Err(refused) => channel.refuse(&id, &refused)?,
                }
            },
            Some(error) = OptionFuture::from(deadline.map(async |(at, error)| {
                sleep_until(at).await;
                error
            })) => break Err(error),
        }
    }
}
