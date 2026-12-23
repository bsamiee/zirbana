#![cfg(any(feature = "netbird", feature = "tailscale"))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod enrollment_keys;
#[cfg(feature = "netbird")]
pub mod netbird;
pub mod peers;
pub mod routes;
#[cfg(feature = "tailscale")]
pub mod tailscale;
