#![cfg_attr(feature = "receive", feature(error_reporter))]
#![cfg_attr(feature = "storage", feature(array_try_map))]

#[cfg(feature = "storage")]
pub mod exceptions;
#[cfg(feature = "export")]
pub mod export;
#[cfg(feature = "storage")]
pub mod latency;
pub mod logs;
pub mod metrics;
#[cfg(feature = "prometheus")]
pub mod prometheus;
#[cfg(feature = "receive")]
pub mod receive;
#[cfg(feature = "storage")]
pub mod releases;
pub mod resources;
pub mod signals;
#[cfg(feature = "storage")]
pub mod storage;
pub mod traces;

#[cfg(feature = "export")]
pub use export::OtlpExporter;
#[cfg(feature = "receive")]
pub use receive::OtlpReceiver;
pub use signals::{Batch, Signal};
#[cfg(feature = "storage")]
pub use storage::TelemetryStore;
