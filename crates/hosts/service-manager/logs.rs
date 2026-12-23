use futures::stream::BoxStream;
use hyper::body::Bytes;
use zirbana_machine::MachineError;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::service::{Scope, ServiceId};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn logs(&self, service: &ServiceId, tail: usize, follow: bool) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, ServiceError> {
        let ServiceId { name, scope } = service;
        let lines = tail.to_string();
        let command = match self.manager {
            Manager::Launchd => {
                let log = self.text(name, &self.log_path(service))?;
                ["tail", "-n", &lines].into_iter().chain(follow.then_some("-F")).map(str::to_owned).chain([log]).collect::<Vec<_>>()
            }
            Manager::Systemd => ["journalctl", "--no-pager", "--output=json", "--lines", &lines]
                .into_iter()
                .chain((*scope == Scope::User).then_some("--user"))
                .chain(follow.then_some("--follow"))
                .map(str::to_owned)
                .chain(["--unit".to_owned(), format!("{name}.service")])
                .collect(),
        };
        Ok(self.machine.stream(command, (*scope).into()).await?)
    }
}
