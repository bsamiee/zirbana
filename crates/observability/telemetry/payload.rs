use std::io;

use jiff::Timestamp;
use prost::bytes::Bytes;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Batch, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Payload {
    pub signal: Signal,
    pub protobuf: Bytes,
    pub provenance: Option<Provenance>,
}

impl From<&Batch> for Payload {
    fn from(batch: &Batch) -> Self { Self { signal: batch.signal(), protobuf: batch.to_protobuf().into(), provenance: None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub id: Uuid,
    pub recorded: Timestamp,
    pub received: Option<Timestamp>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Acceptance {
    pub store: Option<Uuid>,
    pub rejected: u64,
    pub message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn read(mut source: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    Ok(bytes)
}
