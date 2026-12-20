use std::collections::BTreeSet;
use std::error::Report;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

use super::Policy;
use super::ledger::{Call, Command, Reply};
use crate::SessionError;
use crate::wire::{self, Channel, Incoming, Method};

pub(super) async fn serve(id: u64, stream: impl AsyncRead + AsyncWrite + Unpin, dispatch: &mpsc::UnboundedSender<Call>, policy: Policy) -> (u64, Result<(), SessionError>) {
    (id, run(id, Channel::new(stream, policy.frame_limit, 0), dispatch, policy).await)
}

async fn run(connection: u64, mut channel: Channel<impl AsyncRead + AsyncWrite + Unpin>, dispatch: &mpsc::UnboundedSender<Call>, policy: Policy) -> Result<(), SessionError> {
    let mut pending = FuturesUnordered::new();
    let mut ids = BTreeSet::new();
    let mut unheld = policy.connection_timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    let mut writing = None;
    loop {
        let reading = channel.pending() < policy.max_pending.get();
        writing = channel.has_output().then(|| writing.or_else(|| policy.write_timeout.and_then(|timeout| Instant::now().checked_add(timeout)))).flatten();
        let deadline = unheld.into_iter().chain(writing).min();
        let frame = tokio::select! {
            frame = channel.step(reading) => match frame? {
                Some(Ok(line)) => match wire::incoming(&line) {
                    Ok(Incoming::Request(request)) => {
                        let id = request.id.into_owned();
                        let id = if ids.contains(&id) { Id::Null } else { id };
                        let result = match Method::parse(&request.method) {
                            _ if id == Id::Null => Err(ErrorCode::InvalidRequest.into()),
                            _ if pending.len() >= policy.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                            Some(Method::Hold) => params(request.params.as_deref()).map(Command::Hold),
                            Some(Method::Renew) => params(request.params.as_deref()).map(Command::Renew),
                            Some(Method::Release) => params(request.params.as_deref()).map(Command::Release),
                            Some(Method::Status) if request.params.is_none() => Ok(Command::Status),
                            Some(Method::Ping) if request.params.is_none() => Ok(Command::Ping),
                            Some(Method::Status | Method::Ping) => Err(wire::invalid(".")),
                            _ => Err(ErrorCode::MethodNotFound.into()),
                        };
                        match result {
                            Ok(command) => {
                                let (answer, receive) = oneshot::channel();
                                ids.insert(id.clone());
                                dispatch.send(Call { connection, command, answer }).map_err(|_| SessionError::Closed)?;
                                pending.push(async move { (id, receive.await) });
                                None
                            }
                            Err(error) => Some(reply(&id, Err(&error), policy)?),
                        }
                    }
                    Ok(Incoming::Notification(_)) => None,
                    Err((id, error)) => Some(reply(&id, Err(&error), policy)?),
                },
                Some(Err(error)) => Some(reply(&Id::Null, Err(&wire::parse_refusal(&error)), policy)?),
                None if reading => break Ok(()),
                None => None,
            },
            Some((id, result)) = pending.next() => {
                ids.remove(&id);
                let result = result.map_err(|_| SessionError::Closed)?;
                if matches!(result, Ok(Reply::Label(_))) {
                    unheld = None;
                }
                Some(reply(&id, result.as_ref(), policy)?)
            },
            () = async {
                match deadline {
                    Some(at) => sleep_until(at).await,
                    None => core::future::pending().await,
                }
            } => {
                break Err(match (deadline == writing, policy.write_timeout) {
                    (true, Some(timeout)) => SessionError::WriteTimeout { timeout },
                    _ => SessionError::ConnectionTimeout { timeout: policy.connection_timeout.unwrap_or_default() },
                });
            }
        };
        if let Some(frame) = frame {
            channel.queue(frame);
        }
    }
}

fn params<R: DeserializeOwned>(raw: Option<&serde_json::value::RawValue>) -> Result<R, ErrorObjectOwned> { wire::params(raw, |bytes| wire::decode(bytes).map_err(wire::field_path)) }

fn reply(id: &Id<'_>, result: Result<&Reply, &ErrorObjectOwned>, policy: Policy) -> Result<Bytes, SessionError> {
    wire::response(id, result, policy.frame_limit).or_else(|error| match error {
        SessionError::Encode(_) => wire::response::<()>(id, Err(&wire::internal(Report::new(&error))), policy.frame_limit),
        SessionError::Oversized { .. } => wire::response::<()>(id, Err(&ErrorCode::OversizedRequest.into()), policy.frame_limit),
        other => Err(other),
    })
}
