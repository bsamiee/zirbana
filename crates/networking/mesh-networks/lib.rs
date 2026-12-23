#![cfg(any(feature = "netbird", feature = "tailscale"))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "netbird")]
pub mod netbird;
pub mod peers;
#[cfg(feature = "tailscale")]
pub mod tailscale;

pub use peers::Peers;
