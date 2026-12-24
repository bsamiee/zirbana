use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Probe, Ready, Stop};
use zirbana::hosting::ServiceKind;
use zirbana_docker::containers::files::Upload;
use zirbana_placement::catalog::{Generated, ServiceEngine, memory_limit};
use zirbana_valkey::Server;
use zirbana_valkey::container::{ACCOUNT, DATA, Engine, Installation, PORT, Storage, USERS};

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::{DeploymentError, DriverError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Valkey(pub(super) Engine);

impl Service for Valkey {
    fn containers(&self, ContainerRequest { mode, category, secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
        let password = &secrets[&Generated::Password];
        let storage = match category {
            ServiceKind::KeyValue => Storage::Durable,
            _ => Storage::Cache,
        };
        let installation = Installation { engine: self.0, storage, max_memory: memory_limit(category).map(|limit| limit.0), administrator: password };
        NEVec::new(ServiceContainer {
            command: installation.command(),
            env: BTreeMap::from([(Generated::Password, (self.0.password_variable(), password.clone()))]),
            port: PORT,
            storage: mode.storage(DATA, None),
            ready: self.ready(),
            stop: Stop { .. },
            uploads: vec![Upload { path: USERS.to_owned(), uid: ACCOUNT, gid: ACCOUNT, bytes: installation.users(), .. }],
            ..
        })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PORT, self.ready())]) }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        _: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError> {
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

async fn reconcile_users(target: ServiceTarget<'_>, wanted: &BTreeSet<&str>) -> Result<Vec<DriverError>, DriverError> {
    let server = Server::connect(target.stored.port(PORT)?, target.stored.secret(Generated::Password)?, Ready::within().into()).await?;
    let users = server.observe().await?;
    let planned = target.shares(wanted.iter().copied()).into_iter().map(|user| {
        let password = wanted.contains(user).then(|| target.stored.credential(user, Generated::Password)).transpose()?;
        Ok::<_, RecordError>(users.plan(user, password.as_slice()))
    });
    let (changes, unrecorded): (Vec<_>, Vec<_>) = planned.partition_result();
    let refused = server.apply(&changes.into_iter().flatten().collect::<Vec<_>>()).await.err();
    Ok(unrecorded.into_iter().map(DriverError::from).chain(refused.into_iter().flatten().map(DriverError::from)).collect())
}
