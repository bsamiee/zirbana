// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// Smallest and largest compute of a Neon server.
    Autoscaling from serde_json::Value;
    /// Time such as `5m`, or `never` for compute that always runs.
    SuspendTimeout from &str, String;
    Postgres by postgres;
}

impl Autoscaling {
    pub fn new(min: impl Into<f64>, max: impl Into<f64>) -> Self { Self(Body::default().with("min", min).with("max", max)) }
}

impl SuspendTimeout {
    pub fn never() -> Self { Self(Body::of("never")) }
}

impl Postgres {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection.
    pub fn admits<Form>(self, admits: impl crate::Elements<crate::Admission, Form>) -> Self { Self(self.0.with_items("admits", admits)) }
    /// Credential variable prefix for Neon.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Neon organization ID. Omit it when the API key reaches exactly one organization.
    pub fn organization(self, organization: impl Into<String>) -> Self { Self(self.0.with("organization", organization)) }
    /// Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan.
    pub fn suspend_timeout(self, suspend_timeout: impl Into<SuspendTimeout>) -> Self { Self(self.0.with("suspendTimeout", suspend_timeout)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// PostgreSQL in a Neon project of its own.
///
/// Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running.
///
/// - `region`: The Neon region ID, such as `aws-eu-central-1`.
/// - `size`: Range of compute units that the server scales within. Equal limits keep one size.
#[track_caller]
pub fn postgres(region: impl Into<String>, size: impl Into<Autoscaling>) -> Postgres { Postgres(Body::declared("postgres", Some("neon.postgres"), None).with("region", region).with("size", size)) }
