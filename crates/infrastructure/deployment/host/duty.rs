use core::num::NonZero;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zirbana::daemon::{CommandLine, Daemon, Supervision};
use zirbana::decoding;
use zirbana::reference::Id;
use zirbana_placement::PlanError;
use zirbana_service_manager::supervision::{Restart, Scope, Start, Stop};
use zirbana_service_manager::{Service, ServiceId};

use crate::DeploymentError;
use crate::application::workloads::{Command, Local};
use crate::continuity::schedule::{Retention, Scheduled};
use crate::host::paths::{EngineHome, Location};
use crate::services::postgres::queues::relays::Login;

// --- [VALUES] --------------------------------------------------------------------------

pub const VARIABLE: &str = "ZIRBANA_MAINTENANCE";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Duty {
    Archive(Scheduled),
    Collect(SettingsFile),
    Command(Command),
    Liveness(String),
    Monitor(SettingsFile),
    Prune(Retention),
    Relay(Vec<Login>),
    Workloads(Local),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SettingsFile {
    pub(crate) path: PathBuf,
    pub(crate) revision: String,
}

impl Duty {
    pub(crate) fn command() -> Vec<String> { ["internal", "maintain"].map(str::to_owned).into() }

    pub(crate) fn read(encoded: &str) -> Result<Self, DeploymentError> { Ok(decoding::read(encoded.as_bytes())?) }

    pub(crate) fn encode(&self) -> Result<String, DeploymentError> { Ok(serde_json::to_string(self)?) }

    pub(crate) fn service(&self, id: ServiceId, program: &Path) -> Result<Service, DeploymentError> {
        Ok(Service { id, program: program.display().to_string(), arguments: Self::command(), environment: [(VARIABLE.to_owned(), self.encode()?)].into(), .. })
    }

    pub(crate) fn daemon(&self, name: &str, version: &str) -> Result<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, DeploymentError> {
        let program = EngineHome::System.path(Location::Engine { version }).display().to_string().parse()?;
        Ok(Daemon {
            id: Id::parse_name(name)?,
            command: CommandLine { program, arguments: Self::command() },
            scope: Scope::System,
            env: [(VARIABLE.parse().map_err(PlanError::from)?, self.encode()?.into())].into(),
            keep: Supervision { start: Start::Boot, restart: Restart::Always, stop: Stop::default(), .. },
            on: (),
            ..
        })
    }
}
