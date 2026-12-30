use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::NEVec;
use zirbana_machine::files::Entry;

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::service::{FileKind, Service, ServiceId};
use crate::supervision::{Manager, Scope};
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledService {
    pub service: ServiceId,
    pub path: PathBuf,
    pub command: Option<BTreeSet<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        service.unsupported(self.manager).next().map_or(Ok(()), |(field, value)| Err(self.unsupported(&service.id.name, field, value)))?;
        self.render(service)
    }

    pub(crate) fn render(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        let units = match self.manager {
            Manager::Launchd => launchd::render_job(self, service),
            Manager::Systemd => systemd::render_units(self, service),
        }?;
        Ok(units.into_iter().chain(self.file_record(service)?).collect())
    }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, entry)| match self.identify(scope, &path)? {
            (service, FileKind::Service | FileKind::Plist) => Some(InstalledService { service, path, command: self.command_words(&entry) }),
            _ => None,
        });
        Ok(read.collect())
    }

    pub(crate) fn command_words(&self, unit: &Entry) -> Option<BTreeSet<String>> {
        match (self.manager, unit) {
            (Manager::Launchd, Entry::File(bytes)) => launchd::command_words(bytes),
            (Manager::Systemd, Entry::File(bytes)) => systemd::command_words(bytes),
            (Manager::Launchd | Manager::Systemd, Entry::Link(_)) => None,
        }
    }
}
