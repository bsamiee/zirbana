use http::header::{HeaderMap, HeaderName};
use jiff::Timestamp;
use prost::bytes::Bytes;
use uuid::Uuid;

use crate::{Batch, Signal};

// --- [VALUES] --------------------------------------------------------------------------

const BATCH_ID: HeaderName = HeaderName::from_static("otlp-batch-id");
const BATCH_TIME: HeaderName = HeaderName::from_static("otlp-batch-time");
const HISTORY_TIME: HeaderName = HeaderName::from_static("otlp-history-time");
pub(crate) const STORE_ID: HeaderName = HeaderName::from_static("otlp-store-id");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Payload {
    pub signal: Signal,
    pub protobuf: Bytes,
    pub provenance: Provenance,
}

impl From<&Batch> for Payload {
    fn from(batch: &Batch) -> Self { Self { signal: batch.signal(), protobuf: batch.to_protobuf().into(), provenance: Provenance::default() } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Acceptance {
    pub store: Option<Uuid>,
    pub rejected: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub id: Uuid,
    pub recorded: Timestamp,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Provenance {
    pub identity: Option<Identity>,
    pub history: Option<Timestamp>,
}

impl Provenance {
    #[cfg(feature = "receive")]
    pub(crate) fn read(headers: &HeaderMap) -> Self {
        let text = |name| headers.get(name)?.to_str().ok();
        let time = |name| Timestamp::from_nanosecond(text(name)?.parse().ok()?).ok();
        let identity = text(BATCH_ID).and_then(|id| id.parse().ok()).zip(time(BATCH_TIME)).map(|(id, recorded)| Identity { id, recorded });
        Self { identity, history: time(HISTORY_TIME) }
    }

    #[cfg(feature = "export")]
    pub(crate) fn write(self, headers: &mut HeaderMap) {
        let times = [(BATCH_TIME, self.identity.map(|identity| identity.recorded)), (HISTORY_TIME, self.history)];
        let times = times.into_iter().filter_map(|(name, time)| Some((name, time?.as_nanosecond().to_string())));
        let entries = self.identity.map(|identity| (BATCH_ID, identity.id.to_string())).into_iter().chain(times);
        headers.extend(entries.filter_map(|(name, value)| Some((name, http::HeaderValue::try_from(value).ok()?))));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "export")]
pub(crate) fn store_id(headers: &HeaderMap) -> Option<Uuid> { headers.get(STORE_ID)?.to_str().ok()?.parse().ok() }
