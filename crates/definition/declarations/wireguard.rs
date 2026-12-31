// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Network by network;
}

impl Network {
    /// Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames.
    pub fn mtu(self, mtu: impl Into<i64>) -> Self { Self(self.0.with("mtu", mtu)) }
    /// UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", port)) }
    /// Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it.
    pub fn range(self, range: impl Into<String>) -> Self { Self(self.0.with("range", range)) }
    /// Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards.
    pub fn relay(self, relay: impl Into<crate::Machine>) -> Self { Self(self.0.with("relay", relay)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it.
#[track_caller]
pub fn network() -> Network { Network(Body::declared("network", Some("wireguard.network"), None)) }
