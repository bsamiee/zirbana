#![cfg_attr(feature = "client", feature(default_field_values, error_reporter))]
#![cfg_attr(feature = "transfers", feature(macro_metavar_expr_concat, nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

mod endpoint;

cfg_select! {
    feature = "client" => {
        #[cfg(feature = "transfers")]
        mod archives;
        pub mod buckets;
        mod capabilities;
        #[cfg(feature = "docker")]
        pub mod container;
        mod objects;
        mod s3;
        #[cfg(feature = "servers")]
        pub mod servers;
        #[cfg(feature = "transfers")]
        pub mod transfers;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use endpoint::{ChecksumMode, Endpoint, PORT, REGION};

cfg_select! {
    feature = "client" => {
        #[cfg(feature = "transfers")]
        pub use archives::{BucketArchive, BucketCapture, BucketChanges, BucketError, BucketRestore, BucketSnapshot, RestoreConditions};
        pub use capabilities::{Capabilities, Enforcement, ObjectProperty, Versioning};
        pub use objects::Object;
        pub use s3::ObjectStorage;
    }
    _ => {}
}
