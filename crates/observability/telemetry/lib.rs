#![feature(default_field_values)]
#![cfg_attr(any(feature = "receive", all(feature = "export", feature = "storage")), feature(error_reporter))]
#![cfg_attr(any(feature = "export", feature = "prometheus"), feature(once_cell_try))]
#![cfg_attr(feature = "signals", feature(impl_restriction))]
#![cfg_attr(feature = "storage", feature(type_changing_struct_update))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "export")]
pub mod export;
#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
mod histogram;
pub mod metrics;
#[cfg(any(feature = "export", feature = "receive", feature = "storage"))]
mod payload;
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
mod traffic;

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "export")]
pub use export::OtlpExporter;
pub use histogram::{Estimate, Histogram, Spacing};
#[cfg(any(feature = "export", feature = "receive", feature = "storage"))]
pub use payload::{Acceptance, Payload, Provenance};
pub use protocol::Protocol;
#[cfg(feature = "receive")]
pub use receive::OtlpReceiver;
#[cfg(feature = "serve")]
pub use serve::TelemetryServer;
#[cfg(feature = "signals")]
pub use signals::{Batch, ServiceIdentity, Signal};
#[cfg(feature = "storage")]
pub use storage::TelemetryStore;
pub use traffic::{Outcomes, Traffic};
