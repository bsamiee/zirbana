use crate::names::VariableName;
use crate::provider::{Admission, ProviderName};
use crate::quantities::{ComputeUnits, Duration};
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(
    rename = "neon.Postgres",
    description = "PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take \
        queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running."
)]
pub struct Postgres {
    #[schemars(description = "The Neon region ID, such as `aws-eu-central-1`.")]
    pub region: ProviderName,
    #[schemars(description = "Range of compute units that the server scales within. Equal limits keep one size.")]
    pub size: Autoscaling,
    #[schemars(description = "Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new \
        one is the default of your Neon plan.")]
    pub suspend_timeout: Option<SuspendTimeout> = None,
    #[schemars(description = "Neon organization ID. Omit it when the API key reaches exactly one organization.")]
    pub organization: Option<ProviderName> = None,
    #[schemars(description = "Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines \
        alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection.")]
    pub admits: Option<Vec<Admission>> = None,
    #[schemars(description = "Credential variable prefix for Neon.")]
    pub credential: Option<VariableName> = None,
}

#[record(Copy, PartialOrd, Ord, derive_more::Display)]
#[schemars(rename = "neon.Autoscaling", description = "Smallest and largest compute of a Neon server.")]
#[display("{min}{}", Some(max).filter(|max| *max != min).map_or_default(|max| format!("-{max}")))]
pub struct Autoscaling {
    pub min: ComputeUnits,
    pub max: ComputeUnits,
}

#[record(Copy, PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[serde(expecting = "expected a time such as `5m`, or `never`")]
#[schemars(rename = "neon.SuspendTimeout", description = "Time such as `5m`, or `never` for compute that always runs.")]
pub enum SuspendTimeout {
    #[display("never")]
    Never,
    #[serde(untagged)]
    #[display("{_0}")]
    #[from]
    After(Duration),
}
