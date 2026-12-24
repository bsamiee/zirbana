use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Probe, Ready, Stop};
use zirbana::hosting::ServiceKind;
use zirbana_placement::catalog::{Generated, ServiceEngine, memory_limit};
use zirbana_valkey::Server;
use zirbana_valkey::container::{DATA, Engine, PORT, ServerConfig, Storage};

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Valkey(pub(super) Engine);

impl Service for Valkey {
    fn containers(&self, ContainerRequest { mode, category, secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
        let password = &secrets[&Generated::Password];
        let storage = match category {
            ServiceKind::KeyValue => Storage::Durable,
            _ => Storage::Cache,
        };
        let server = ServerConfig { engine: self.0, storage, max_memory: memory_limit(category).map(|limit| limit.0), administrator: password };
        NEVec::new(ServiceContainer {
            command: server.command(),
            env: BTreeMap::from([(Generated::Password, (Engine::PASSWORD_VARIABLE, password.clone()))]),
            port: PORT,
            storage: mode.storage(DATA, None),
            ready: self.ready(),
            stop: Stop { .. },
            uploads: vec![server.users()],
            ..
        })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PORT, self.ready())]) }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        _: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DeploymentError>), DeploymentError> {
        let wanted = shares.requests.iter().map(|request| request.share.native_name.as_str()).collect();
        Ok((BTreeSet::new(), reconcile_users(target, &wanted).await.unwrap_or_else(|failure| vec![failure])))
    }
}

impl Valkey {
    fn ready(&self) -> Ready<NonZero<u16>> { Ready::Probe { probe: Probe::Exec(self.0.ready()), .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn engine(placed: ServiceEngine) -> Option<Engine> {
    match placed {
        ServiceEngine::Redis => Some(Engine::Redis),
        ServiceEngine::Valkey => Some(Engine::Valkey),
        _ => None,
    }
}

async fn reconcile_users(target: ServiceTarget<'_>, wanted: &BTreeSet<&str>) -> Result<Vec<DeploymentError>, DeploymentError> {
    let server = Server::connect(target.stored.port(PORT)?, target.stored.secret(Generated::Password)?, Ready::within().into()).await?;
    let users = target.shares(wanted.iter().copied()).into_iter().map(|user| {
        let password = wanted.contains(user).then(|| target.stored.credential(user, Generated::Password)).transpose()?;
        Ok::<_, RecordError>((user, password.into_iter().collect::<Vec<_>>()))
    });
    let (users, unrecorded): (BTreeMap<_, _>, Vec<_>) = users.partition_result();
    let refused = server.reconcile(&users).await.err();
    Ok(unrecorded.into_iter().map(DeploymentError::from).chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}
