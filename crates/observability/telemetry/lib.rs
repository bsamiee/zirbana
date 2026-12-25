#![cfg_attr(any(feature = "export", feature = "storage"), feature(default_field_values))]
#![cfg_attr(all(feature = "export", feature = "storage"), feature(error_reporter))]

use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

cfg_select! {
    feature = "signals" => {
        #[cfg(feature = "export")]
        pub mod export;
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
        pub use signals::{Batch, ServiceIdentity, Signal};
        #[cfg(feature = "storage")]
        pub use storage::TelemetryStore;
    }
    _ => {}
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::EnumString, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "OtlpProtocol"))]
#[strum(ascii_case_insensitive)]
pub enum Protocol {
    #[serde(rename = "grpc")]
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[serde(rename = "http/protobuf")]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[serde(rename = "http/json")]
    #[strum(serialize = "http/json")]
    HttpJson,
}
