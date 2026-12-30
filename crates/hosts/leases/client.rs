use std::collections::BTreeSet;

use futures::{SinkExt, StreamExt};
use jsonrpsee_types::Id;
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LinesCodec};

use crate::protocol::{self, Method, Performance, Release};
use crate::{Handle, Lease, LeaseError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Client<T> {
    stream: Framed<T, LinesCodec>,
    calls: u64,
    acquiring: BTreeSet<u64>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self { stream: Framed::new(transport, LinesCodec::new()), calls: 0, acquiring: BTreeSet::new() } }

    pub async fn lease<V: DeserializeOwned>(mut self, request: &impl Serialize) -> Result<(Held<T>, V), LeaseError> {
        let Lease { handle, values } = self.acquire(request).await?;
        Ok((Held { client: self, handle }, values))
    }

    pub async fn acquire<V: DeserializeOwned>(&mut self, request: &impl Serialize) -> Result<Lease<V>, LeaseError> { self.call(Method::Acquire, request).await }

    pub async fn perform(&mut self, handle: &Handle, action: &impl Serialize) -> Result<(), LeaseError> { self.call(Method::Perform, &Performance { handle, action }).await }

    pub async fn release(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, &Release { handle }).await }

    pub async fn status<S: DeserializeOwned>(&mut self) -> Result<S, LeaseError> { self.call(Method::Status, &()).await }

    pub async fn closed(&mut self) -> LeaseError {
        let mut passing = async || {
            let line = self.receive().await?;
            self.pass_over(&line).await
        };
        loop {
            if let Err(ended) = passing().await {
                break ended;
            }
        }
    }

    // --- [CALLS]

    async fn call<V: DeserializeOwned>(&mut self, method: Method, params: &impl Serialize) -> Result<V, LeaseError> {
        let call = self.send(method, params).await?;
        loop {
            let line = self.receive().await?;
            match protocol::outcome(&line)? {
                (Id::Number(answered), _) if answered != call => self.pass_over(&line).await?,
                (_, outcome) => {
                    self.acquiring.remove(&call);
                    break outcome;
                }
            }
        }
    }

    async fn send(&mut self, method: Method, params: &impl Serialize) -> Result<u64, LeaseError> {
        self.calls += 1;
        let call = self.calls;
        let line = protocol::request(call, method, params)?;
        self.acquiring.extend(matches!(method, Method::Acquire).then_some(call));
        self.stream.send(line).await?;
        Ok(call)
    }

    async fn receive(&mut self) -> Result<String, LeaseError> { Ok(self.stream.next().await.ok_or(LeaseError::Closed)??) }

    async fn pass_over(&mut self, line: &str) -> Result<(), LeaseError> {
        match protocol::outcome::<Lease<IgnoredAny>>(line)? {
            (Id::Number(call), acquired) if self.acquiring.remove(&call) => match acquired {
                Ok(Lease { handle, .. }) => self.send(Method::Release, &Release { handle }).await.map(drop),
                Err(_) => Ok(()),
            },
            _ => Ok(()),
        }
    }
}

#[derive(Debug)]
#[must_use = "the lease ends once this is dropped"]
pub struct Held<T> {
    client: Client<T>,
    handle: Handle,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Held<T> {
    pub async fn perform(&mut self, action: &impl Serialize) -> Result<(), LeaseError> { self.client.perform(&self.handle, action).await }

    pub async fn release(mut self) -> Result<(), LeaseError> { self.client.release(self.handle).await }

    pub async fn closed(&mut self) -> LeaseError { self.client.closed().await }
}
