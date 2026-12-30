// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Smallest and largest compute of a Neon server.
    Autoscaling(min: f64, max: f64) {}
}

crate::declaration::choice! {
    /// Time such as `5m`, or `never` for compute that always runs.
    SuspendTimeout {
        fn never = "never";
        from text;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running.
    pub fn postgres(
        /// The Neon region ID, such as `aws-eu-central-1`.
        region: String,
        /// Range of compute units that the server scales within. Equal limits keep one size.
        size: Autoscaling,
    ) -> Postgres {
        kind { tag: "neon.postgres" }
        options {
            /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection.
            admits: [crate::Admission];
            /// Credential variable prefix for Neon.
            credential: String;
            /// Neon organization ID. Omit it when the API key reaches exactly one organization.
            organization: String;
            /// Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan.
            suspend_timeout = "suspendTimeout": SuspendTimeout;
        }
    }
}
