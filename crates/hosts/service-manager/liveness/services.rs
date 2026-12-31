use std::collections::{BTreeMap, HashMap};

use futures::{Stream, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use super::{Change, Kind, Probes, Process, Programs};
use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::service::ServiceId;
use crate::status::ActiveState;
use crate::supervision::Scope;
use crate::supervisor::Control;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Supervised {
    pub user: Option<String>,
    pub probes: Probes,
}

#[derive(Debug)]
pub struct Services {
    pub manager: ServiceManager,
    pub scope: Scope,
    pub programs: BTreeMap<String, Supervised>,
}

impl Services {
    fn id(&self, name: &str) -> ServiceId { ServiceId::new(name.to_owned(), self.scope) }
}

impl Programs for Services {
    const KIND: Kind = Kind::Service;

    type Error = ServiceError;

    fn changes(&self) -> impl Stream<Item = Change> { stream::iter([Change::Listed(self.programs.keys().cloned().collect())]) }

    async fn probes(&self, name: &str) -> Result<Option<Probes>, ServiceError> { Ok(self.programs.get(name).map(|program| program.probes.clone())) }

    async fn observe(&self, name: &str) -> Result<Option<Process>, ServiceError> {
        let serving = self.manager.status(&self.id(name)).await?.filter(|status| status.active.is_none_or(|active| matches!(active, ActiveState::Active | ActiveState::Reloading)));
        Ok(serving.and_then(|status| status.start()).map(|start| Process { name: name.to_owned(), start, labels: HashMap::new(), .. }))
    }

    async fn execute(&self, name: &str, words: &NEVec<String>) -> Result<(), ServiceError> {
        let user = self.programs.get(name).and_then(|program| program.user.as_deref());
        let machine = self.manager.machine.with_privilege(self.scope.into());
        Ok(machine.exec(self.manager.manager.login(user).chain(words.iter().map(String::as_str))).await.map(drop)?)
    }

    async fn restart(&self, name: &str) -> Result<(), ServiceError> { self.manager.control(&self.id(name), Control::TryRestart).await }
}
