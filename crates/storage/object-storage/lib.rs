#![cfg_attr(feature = "client", feature(default_field_values, error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

mod endpoint;

cfg_select! {
    feature = "client" => {
        #[cfg(feature = "transfers")]
        mod archives;
        pub mod buckets;
        #[cfg(feature = "docker")]
        pub mod container;
        mod objects;
        mod s3;
        #[cfg(feature = "tenants")]
        pub mod tenants;
        #[cfg(feature = "transfers")]
        pub mod transfers;

        #[cfg(feature = "transfers")]
        pub use archives::{BucketArchive, BucketCapture, BucketChanges, BucketError, BucketRestore, BucketSnapshot, RestoreConditions};
        pub use objects::ObjectProperty;
        pub use s3::ObjectStorage;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use endpoint::{AddressingStyle, ChecksumMode, Endpoint};
