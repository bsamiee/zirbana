use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use secrecy::SecretString;
use tokio::fs::File;
use tokio::net::TcpStream;
use zirbana::app::process::{Probe, Ready};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::quantities::Size;
use zirbana_docker::DockerError;
use zirbana_placement::catalog::Generated;
use zirbana_valkey::container::{DATA, Dataset, Engine, ServerConfig, Storage};
use zirbana_valkey::{PORT, Server, copy_dataset};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready::Probe { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(engine: Engine, category: ServiceKind, memory: Option<Size>, secrets: &BTreeMap<Generated, SecretString>) -> ServiceContainer {
    let password = &secrets[&Generated::Password];
    let storage = if category == ServiceKind::Resource(ResourceKind::Kv) { Storage::Durable } else { Storage::Cache };
    let server = ServerConfig { engine, storage, max_memory: memory.map(|Size(bytes)| bytes), administrator: password };
    let (port, ready) = ready(engine);
    ServiceContainer { command: server.command(), env: vec![(Engine::PASSWORD_VARIABLE, password.clone())], uploads: vec![server.users()], volume: Some(DATA), port, ready }
}

async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let connecting = async |port| work(Server::connect(port, target.stored.secret(Generated::Password)?, Ready::within().into()).await?).await;
    target.docker.with_loopback(target.stored.port(PORT)?, connecting).await
}

pub(crate) async fn copy(target: ServiceTarget<'_>, engine: Engine, output: &mut File) -> Result<Dataset, DeploymentError> {
    let (docker, container) = (target.docker, target.container());
    let captured = connected(target, async |server| Ok(server.statistics().await?.time)).await?;
    let copying =
        async |port: NonZero<u16>| Ok::<_, DeploymentError>(copy_dataset(TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?, target.stored.secret(Generated::Password)?, output).await?);
    docker.with_loopback(target.stored.port(PORT)?, copying).await?;
    let id = docker.container(&container).await?.and_then(|held| held.image).ok_or_else(|| DockerError::Missing { subject: format!("image of container {container}") })?;
    let digests = docker.image(&id, None).await?.map(|image| image.digests);
    Ok(Dataset { engine, captured, image: digests.into_iter().flatten().next().unwrap_or(id) })
}

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.other_data(known).await?)).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> { connected(target, async |server| Ok(server.clear(name).await?)).await }

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let users = target.shares(requests).into_iter().map(|user| {
        let wanted = requests.iter().filter(|request| request.share.native_name == user);
        Ok((user, wanted.map(|_| target.stored.credential(user, Generated::Password)).collect::<Result<Vec<_>, _>>()?))
    });
    let (users, unrecorded): (BTreeMap<_, _>, Vec<DeploymentError>) = users.partition_result();
    let refused = connected(target, async |server| Ok(server.reconcile(&users).await.err())).await?;
    Ok(unrecorded.into_iter().chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}
