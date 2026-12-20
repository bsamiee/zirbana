use hmac_sha256::Hash;
use futures::{SinkExt, StreamExt};
use jsonrpsee_types::{Id, Request};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LinesCodec};
use zirbana_document::session::{HoldParams, Label, ServeMethod};

use crate::error::LeaseError;
use crate::protocol::{answered, codec};

#[derive(Debug)]
pub struct Lease<T> {
    framed: Framed<T, LinesCodec>,
    acknowledgement: String,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Lease<T> {
    pub async fn hold(connection: T, label: &Label) -> Result<Self, LeaseError> {
        let id = Id::Number(0);
        let params = serde_json::value::to_raw_value(&HoldParams { label: label.clone() })?;
        let mut framed = Framed::new(connection, codec());
        framed.send(serde_json::to_string(&Request::borrowed(&ServeMethod::Hold.to_string(), Some(&params), id.clone()))?).await?;
        let line = framed.next().await.transpose()?.ok_or(LeaseError::Closed)?;
        let held: Label = answered(&line, &id)?;
        (held == *label).ok_or_else(|| LeaseError::Mismatch { expected: label.clone(), received: held })?;
        Ok(Self { framed, acknowledgement: line })
    }

    pub fn acknowledgement(&self) -> &str { &self.acknowledgement }

    pub async fn closed(&mut self) -> LeaseError {
        match self.framed.next().await {
            None => LeaseError::Closed,
            Some(Err(error)) => error.into(),
            Some(Ok(_)) => LeaseError::Unexpected,
        }
    }
}

// --- [IDENTITY] ------------------------------------------------------------------------

#[must_use]
pub fn label(pid: u32, start: u64, group: u32, namespace: Option<u64>) -> Label {
    let caller = namespace.map_or_else(|| format!("{pid}:{start}:{group}"), |inode| format!("{pid}:{start}:{group}:{inode}"));
    #[expect(clippy::expect_used, reason = "The hex text of a 32-byte digest holds 64 characters")]
    Label::try_new(hex::encode(Hash::hash(caller.as_bytes()))).expect("a digest's hex text")
}
