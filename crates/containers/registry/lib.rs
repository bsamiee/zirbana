#![feature(normalize_lexically)]

pub mod client;
pub mod credentials;
mod errors;
pub mod index;
pub mod layout;
pub mod platforms;
mod referrers;

pub use client::{Client, PinnedImage};
pub use credentials::{AuthConfig, Credential, Host};
pub use errors::RegistryError;
pub use index::Variant;
pub use layout::Layout;
