use core::fmt::Display;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use zirbana_service_manager::{File, Service, ServiceId};

use super::Run;
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Output<'output> = dyn FnMut(&dyn Display) -> Result<(), DeploymentError> + 'output;

pub(crate) trait Duty: DeserializeOwned + Serialize {
    const NAME: &'static str;

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError>;

    fn arguments(settings: &Path) -> Vec<String> { ["internal", "maintain", Self::NAME].map(str::to_owned).into_iter().chain([settings.display().to_string()]).collect() }

    fn unit(&self, (id, path): (ServiceId, PathBuf), engine: &Path) -> Result<Service, DeploymentError> {
        let bytes = serde_json::to_vec(self)?;
        Ok(Service { id, program: engine.display().to_string(), arguments: Self::arguments(&path), files: [(path, File { bytes, .. })].into(), .. })
    }
}
