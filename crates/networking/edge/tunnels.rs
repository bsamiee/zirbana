use serde::{Deserialize, Serialize};
use uuid::Uuid;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cloudflare")]
pub mod cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inactive,
    Down,
    Degraded,
    Healthy,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tunnel {
    pub id: Uuid,
    pub name: String,
    pub status: Status,
    pub hostname: String,
}
