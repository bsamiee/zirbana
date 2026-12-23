use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

impl Os {
    #[must_use]
    pub const fn default_path(self) -> &'static str {
        match self {
            Self::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
            Self::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Whose supervisor runs a daemon.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scope {
    #[schemars(description = "Its user's, as that user.")]
    User,
    #[schemars(description = "The system's.")]
    System,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    target_os = "linux" => Os::Linux,
};

pub const HOUSEKEEPING_MINUTES: u8 = 15;

pub mod paths;
