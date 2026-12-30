#![feature(default_field_values)]
#![cfg_attr(feature = "suppliers", feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

mod export;
#[cfg(feature = "suppliers")]
pub mod filesystems;
#[cfg(feature = "archives")]
mod manifest;
#[cfg(feature = "suppliers")]
pub mod offers;

cfg_select! {
    feature = "machine" => {
        pub mod catalog;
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
        pub mod versions;

        pub use data::{Data, Snapshots};
        pub use directory::{Capture, Restoration};
        pub use errors::{HandshakeError, Look, MountRefusal, ServerError, VolumeError, VolumeRefusal};
        pub use folders::{Contents, DataFolders, Folders, Permissions, Restored, RestoredVersion, StoredVersion, VersionFolders, subpath};
        pub use obstacles::Obstacle;
        pub use trees::{Attributes, Basis, Copied, Tree, Writers};
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use export::{Authentication, Export, Locality, Network, Transport, Version};
#[cfg(feature = "archives")]
pub use manifest::{Summary, VersionId};
pub use url::Host;
