use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cloudflare")]
pub mod cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRule {
    pub id: String,
    pub revision: String,
}
