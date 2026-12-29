#![cfg_attr(any(feature = "export", feature = "storage"), feature(default_field_values))]
#![cfg_attr(all(feature = "export", feature = "storage"), feature(error_reporter))]
#![cfg_attr(feature = "prometheus", feature(once_cell_try))]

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
#[cfg(feature = "signals")]
pub mod signals;
#[cfg(feature = "storage")]
pub mod storage;

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "export")]
pub use export::OtlpExporter;
pub use protocol::Protocol;
#[cfg(feature = "receive")]
pub use receive::OtlpReceiver;
#[cfg(feature = "signals")]
pub use signals::{Batch, ServiceIdentity, Signal};
#[cfg(feature = "storage")]
pub use storage::TelemetryStore;
