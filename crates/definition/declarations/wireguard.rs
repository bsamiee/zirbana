// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it.
    pub fn network() -> Network {
        kind { tag: "wireguard.network" }
        options {
            /// Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames.
            mtu: i64;
            /// UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone.
            port: i64;
            /// Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it.
            range: String;
            /// Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards.
            relay: crate::Machine;
        }
    }
}
