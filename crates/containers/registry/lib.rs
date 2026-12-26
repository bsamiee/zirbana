#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
pub mod credentials;
mod errors;
#[cfg(feature = "layout")]
pub mod layout;
mod manifest;
pub mod platforms;
mod repository;
mod transfer;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, Connection, PinnedImage};
pub use credentials::{AuthConfig, Credential, Host};
pub use errors::RegistryError;
#[cfg(feature = "layout")]
pub use layout::Layout;
pub use manifest::{Variant, canonical_digest, decode, sha256};
pub use repository::tagged;
