#![cfg_attr(any(feature = "netbird", feature = "tailscale", feature = "wireguard"), feature(default_field_values))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
#[cfg(any(feature = "netbird", feature = "tailscale"))]
mod control_plane;
pub mod isolation;
mod mesh;
#[cfg(feature = "netbird")]
pub mod netbird;
pub mod peers;
#[cfg(feature = "tailscale")]
pub mod tailscale;
#[cfg(feature = "wireguard")]
pub mod wireguard;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use mesh::{Departure, Detachment, Enrollment, Membership, Mesh, MeshError, Prerequisite};
