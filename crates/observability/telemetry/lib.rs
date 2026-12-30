#![cfg_attr(any(feature = "export", feature = "prometheus", feature = "receive", feature = "storage"), feature(default_field_values))]
#![cfg_attr(any(feature = "receive", all(feature = "export", feature = "storage")), feature(error_reporter))]
#![cfg_attr(feature = "prometheus", feature(once_cell_try))]
#![cfg_attr(feature = "storage", feature(impl_restriction))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "export")]
pub mod export;
#[cfg(feature = "signals")]
pub mod metrics;
#[cfg(feature = "prometheus")]
pub mod prometheus;
mod protocol;
#[cfg(feature = "receive")]
pub mod receive;
#[cfg(feature = "serve")]
pub mod serve;
#[cfg(feature = "signals")]
pub mod signals;
#[cfg(feature = "storage")]
pub mod storage;

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "export")]
pub use export::OtlpExporter;
pub use protocol::Protocol;
#[cfg(any(feature = "export", feature = "receive"))]
pub use protocol::exchange::{Acceptance, Identity, Payload, Provenance};
#[cfg(feature = "receive")]
pub use receive::OtlpReceiver;
#[cfg(feature = "serve")]
pub use serve::TelemetryServer;
#[cfg(feature = "signals")]
pub use signals::{Batch, ServiceIdentity, Signal};
#[cfg(feature = "storage")]
pub use storage::TelemetryStore;
