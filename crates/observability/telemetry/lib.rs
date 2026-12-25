#![cfg_attr(any(feature = "export", feature = "receive", feature = "storage"), feature(default_field_values))]
#![cfg_attr(any(feature = "receive", all(feature = "export", feature = "storage")), feature(error_reporter))]
#![cfg_attr(all(feature = "export", feature = "storage"), feature(vec_deque_extract_if))]

#[cfg(feature = "export")]
pub mod export;
#[cfg(any(feature = "export", feature = "prometheus"))]
mod http;
pub mod metrics;
#[cfg(feature = "prometheus")]
pub mod prometheus;
#[cfg(feature = "receive")]
pub mod receive;
pub mod signals;
#[cfg(feature = "storage")]
pub mod storage;

#[cfg(feature = "export")]
pub use export::OtlpExporter;
#[cfg(feature = "receive")]
pub use receive::OtlpReceiver;
pub use signals::{Batch, Protocol, ServiceIdentity, Signal};
#[cfg(feature = "storage")]
pub use storage::TelemetryStore;
