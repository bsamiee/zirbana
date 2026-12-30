#![feature(default_field_values, mut_restriction, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
mod connection;
mod content;
pub mod credentials;
mod errors;
#[cfg(feature = "layout")]
pub mod layout;
mod manifest;
pub mod platforms;
mod reference;
pub mod removal;
mod repository;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, ResolvedImage};
pub use connection::Connection;
pub use credentials::{AuthConfig, Credential, Credentials, Host};
pub use errors::RegistryError;
#[cfg(feature = "layout")]
pub use layout::Layout;
pub use manifest::{Variant, sha256};
pub use reference::{PinnedImage, tagged};
