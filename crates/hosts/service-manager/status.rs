use core::num::NonZero;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_terminal::process::ExitStatus;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessState {
    #[default]
    NotLoaded,
    Running {
        pid: NonZero<u32>,
    },
    #[serde(untagged)]
    Ended(ExitStatus),
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ActiveState {
    Active,
    Activating,
    #[strum(serialize = "reloading", serialize = "refreshing")]
    Reloading,
    Deactivating,
    Inactive,
    Failed,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, strum::EnumString)]
#[display(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum LoadState {
    BadSetting,
    Error,
    Loaded,
    Masked,
    Merged,
    NotFound,
    Stub,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, strum::EnumString)]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum SystemState {
    Initializing,
    Starting,
    Running,
    Degraded,
    Maintenance,
    Stopping,
    Offline,
    Unknown,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display, strum::EnumString)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum UnitResult {
    Success,
    Resources,
    Protocol,
    Timeout,
    ExitCode,
    Signal,
    CoreDump,
    Watchdog,
    ExecCondition,
    OomKill,
    StartLimitHit,
    #[serde(untagged)]
    #[display("{_0}")]
    #[strum(disabled)]
    Other(String),
}

impl From<String> for UnitResult {
    fn from(result: String) -> Self { result.parse().unwrap_or(Self::Other(result)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedCommand {
    pub command: Vec<String>,
    pub exit: Option<ExitStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    pub is_running: bool,
    pub result: UnitResult,
    pub commands: Vec<ExecutedCommand>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
    pub process: ProcessState,
    pub active: Option<ActiveState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub since: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub exited_at: Option<Timestamp>,
    pub enabled: Option<bool>,
    pub restarts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    pub finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<UnitResult>,
    pub needs_reload: bool,
    pub masked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub next: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub last: Option<Timestamp>,
    pub fragment: Option<PathBuf>,
    pub drop_ins: Vec<PathBuf>,
}

impl ServiceStatus {
    #[must_use]
    pub fn is_active(&self) -> bool { self.active.map_or(self.process != ProcessState::NotLoaded, |state| matches!(state, ActiveState::Active | ActiveState::Activating | ActiveState::Reloading)) }

    #[must_use]
    pub fn needs_stop(&self) -> bool { self.is_active() || matches!(self.process, ProcessState::Running { .. }) }
}
