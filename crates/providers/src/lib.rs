//! One file per vendor: typed vendor values to provider resources.
//!
//! Each file holds what a writer states of its vendor's resources, each value held as written for its vendor alone to refuse at planning, and each
//! type named in the schema by its vendor and its own name (decision 140).

pub mod backblaze;
pub mod cloudflare;
pub mod doppler;
pub mod github;
pub mod hetzner;
