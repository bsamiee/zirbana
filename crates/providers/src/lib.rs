//! One file per vendor: typed vendor values to provider resources.
//!
//! Each file holds what a writer states of its vendor's resources: a name the vendor gives held as written for that vendor alone to refuse at
//! planning, a word of the vendor's closed set refused at decode, and each type named in the schema by its vendor and its own name (decision 140).

pub mod backblaze;
pub mod cloudflare;
pub mod doppler;
pub mod github;
pub mod hetzner;
