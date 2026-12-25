use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use secrecy::SecretString;
use zirbana::app::process::{Probe, Ready};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::quantities::Size;
use zirbana_placement::catalog::Generated;
use zirbana_valkey::Server;
use zirbana_valkey::container::{Engine, PORT, ServerConfig, Storage};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::{DeploymentError, RecordError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready::Probe { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(engine: Engine, category: ServiceKind, memory: Option<Size>, secrets: &BTreeMap<Generated, SecretString>) -> ServiceContainer {
    let password = &secrets[&Generated::Password];
    let storage = if category == ServiceKind::Resource(ResourceKind::Kv) { Storage::Durable } else { Storage::Cache };
    let server = ServerConfig { engine, storage, max_memory: memory.map(|Size(bytes)| bytes), administrator: password };
    let (port, ready) = ready(engine);
    ServiceContainer { command: server.command(), env: vec![(Engine::PASSWORD_VARIABLE, password.clone())], uploads: vec![server.users()], port, ready }
}

async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let connecting = async |port| work(Server::connect(port, target.stored.secret(Generated::Password)?, Ready::within().into()).await?).await;
    target.docker.with_loopback(target.stored.port(PORT)?, connecting).await
}

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.other_data(known).await?)).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> { connected(target, async |server| Ok(server.clear(name).await?)).await }

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let is_wanted = |user: &str| requests.iter().any(|request| request.share.native_name == user);
    let users = target.shares(requests.iter().map(|request| request.share.native_name.as_str())).into_iter().map(|user| {
        let password = is_wanted(user).then(|| target.stored.credential(user, Generated::Password)).transpose()?;
        Ok::<_, RecordError>((user, password.into_iter().collect::<Vec<_>>()))
    });
    let (users, unrecorded): (BTreeMap<_, _>, Vec<_>) = users.partition_result();
    let refused = connected(target, async |server| Ok(server.reconcile(&users).await.err())).await?;
    Ok(unrecorded.into_iter().map(DeploymentError::from).chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}
