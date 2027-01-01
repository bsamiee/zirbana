#![feature(default_field_values)]
#![cfg_attr(feature = "machine", feature(impl_restriction, map_try_insert, type_changing_struct_update))]

// --- [MODULES] -------------------------------------------------------------------------

mod export;
#[cfg(feature = "suppliers")]
pub mod filesystems;
#[cfg(feature = "archives")]
mod manifest;
#[cfg(feature = "suppliers")]
pub mod offers;
mod throughput;

cfg_select! {
    feature = "machine" => {
        mod catalog;
        mod data;
        mod directory;
        mod errors;
        mod folders;
        pub mod handshake;
        mod ledger;
        pub mod mounts;
        mod obstacles;
        pub mod server;
        mod trees;
        mod versions;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use export::{Authentication, Export, Locality, Network, Transport, Tunnel, Version};
#[cfg(feature = "archives")]
pub use manifest::{Summary, VersionId};
pub use throughput::Throughput;
pub use url::Host;

cfg_select! {
    feature = "machine" => {
        pub use catalog::{Listing, Volume};
        pub use directory::Use;
        pub use errors::{HandshakeError, Look, MountRefusal, ServerError, VolumeError, VolumeRefusal};
        pub use folders::{Contents, Data, Dataset, Kind, Permissions, Restored, StoredVersion, subpath};
        pub use obstacles::Obstacle;
        pub use trees::{Attribute, Basis, Copied, Tree, Writers};
        pub use versions::Publication;
    }
    _ => {}
}
