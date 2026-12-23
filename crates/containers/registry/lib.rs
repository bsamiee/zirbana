#![feature(normalize_lexically)]

mod client;
pub mod credentials;
mod errors;
mod index;
mod layout;
pub mod platforms;

pub use client::{Client, InspectedImage, PinnedImage};
pub use credentials::{AuthConfig, Credential, Host};
pub use errors::RegistryError;
pub use index::Variant;
pub use layout::Layout;
