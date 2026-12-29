use futures::{SinkExt, StreamExt};
use jsonrpsee_types::Id;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LinesCodec};

use crate::protocol::{self, Method, Performance, Release};
use crate::{Handle, Lease, LeaseError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Client<T> {
    stream: Framed<T, LinesCodec>,
    calls: u64,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Client<T> {
    #[must_use]
    pub fn new(transport: T) -> Self { Self { stream: Framed::new(transport, LinesCodec::new()), calls: 0 } }

    pub async fn acquire<V: DeserializeOwned>(&mut self, request: &impl Serialize) -> Result<Lease<V>, LeaseError> { self.call(Method::Acquire, request).await }

    pub async fn perform(&mut self, handle: Handle, action: &impl Serialize) -> Result<(), LeaseError> { self.call(Method::Perform, &Performance { handle, action }).await }

    pub async fn release(&mut self, handle: Handle) -> Result<(), LeaseError> { self.call(Method::Release, &Release { handle }).await }

    pub async fn status<S: DeserializeOwned>(&mut self) -> Result<S, LeaseError> { self.call(Method::Status, &()).await }

    pub async fn closed(&mut self) -> LeaseError {
        while let Some(line) = self.stream.next().await {
            if let Err(error) = line {
                return error.into();
            }
        }
        LeaseError::Closed
    }

    async fn call<V: DeserializeOwned>(&mut self, method: Method, params: &impl Serialize) -> Result<V, LeaseError> {
        self.calls += 1;
        self.stream.send(protocol::request(self.calls, method, params)?).await?;
        loop {
            let line = self.stream.next().await.ok_or(LeaseError::Closed)??;
            match protocol::outcome(&line)? {
                (Id::Number(call), _) if call < self.calls => (),
                (_, outcome) => break outcome,
            }
        }
    }
}
