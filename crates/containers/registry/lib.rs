#![feature(nonpoison_mutex, sync_nonpoison)]

mod client;
pub mod credentials;
mod errors;
mod index;
#[cfg(feature = "layout")]
pub mod layout;
pub mod platforms;
mod repository;
#[cfg(feature = "server")]
mod server;
mod transfer;

pub use client::{Client, Connection, PinnedImage};
pub use credentials::{AuthConfig, Credential, Host};
pub use errors::RegistryError;
pub use index::{Variant, canonical_digest, decode, sha256};
#[cfg(feature = "layout")]
pub use layout::Layout;
pub use repository::tagged;
