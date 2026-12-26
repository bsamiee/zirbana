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
use zirbana::values::SettingValue;
use zirbana_valkey::container::{DATA, Dataset, Engine, ServerConfig, Storage, administration};
use zirbana_valkey::{ADMINISTRATOR, PORT, Server, copy_dataset_as};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;
use crate::record::{Authority, InstanceRecord};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(
    engine: Engine,
    category: ServiceKind,
    memory: Option<Size>,
    settings: &BTreeMap<String, SettingValue>,
    stored: InstanceRecord<'_>,
) -> Result<ServiceContainer, crate::RecordError> {
    let (user, password) = stored.administrator(ADMINISTRATOR)?;
    let storage = if category == ServiceKind::Resource(ResourceKind::Kv) { Storage::Durable } else { Storage::Cache };
    let server = ServerConfig { engine, storage, max_memory: memory.map(|Size(bytes)| bytes), administrator: password };
    let (port, ready) = ready(engine);
    let command = server.command(settings.iter().map(|(name, value)| {
        (name.as_str(), match value {
            SettingValue::Boolean(true) => "yes".to_owned(),
            SettingValue::Boolean(false) => "no".to_owned(),
            _ => value.to_string(),
        })
    }));
    let former = stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login);
    Ok(ServiceContainer { command, uploads: administration((user, password), former).into(), volume: Some(DATA), port, ready, .. })
}

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let login = target.stored.administrator(ADMINISTRATOR)?;
    let connecting = async |port| work(Server::connect_as(port, login, Ready::within().into()).await?).await;
    target.docker.with_loopback(target.stored.port(PORT)?, connecting).await
}

pub(crate) async fn copy(target: ServiceTarget<'_>, engine: Engine, output: &mut File) -> Result<Dataset, DeploymentError> {
    let login = target.stored.administrator(ADMINISTRATOR)?;
    let copying = async |port: NonZero<u16>| {
        let captured = Server::connect_as(port, login, Ready::within().into()).await?.statistics().await?.time;
        copy_dataset_as(TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?, login, output).await?;
        Ok::<_, DeploymentError>(captured)
    };
    let captured = target.docker.with_loopback(target.stored.port(PORT)?, copying).await?;
    Ok(Dataset { engine, captured, image: target.docker.image_of(&target.container()).await?.portable() })
}

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let namespaces = target.shares(requests);
    let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
    let users = namespaces.iter().map(|&namespace| {
        let (user, password) = target.stored.login(namespace)?;
        Ok((user, namespace, requested.contains(namespace).then_some(password)))
    });
    let (users, unrecorded): (Vec<_>, Vec<DeploymentError>) = users.partition_result();
    let overlapping = target
        .stored
        .instance
        .credentials
        .overlapping_logins
        .iter()
        .filter_map(|(namespace, held)| {
            let namespace = *namespaces.get(namespace.as_str())?;
            Some((held.user.as_str(), namespace, requested.contains(namespace).then_some(&held.password)))
        })
        .collect::<Vec<_>>();
    let refused = connected(target, async |server| {
        let logins = users.iter().chain(&overlapping).map(|(user, namespace, password)| (*user, *namespace, password.as_slice()));
        let held = target.stored.instance.ownership.iter().flat_map(|ownership| ownership.shares.keys()).map(String::as_str);
        let removed = namespaces.iter().copied().chain(held).filter(|namespace| !requested.contains(namespace));
        Ok(server.reconcile_namespaces(logins, removed).await.err())
    })
    .await?;
    Ok(unrecorded.into_iter().chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}

pub(crate) async fn rotate(target: ServiceTarget<'_>, user: &str, namespace: &str, password: Option<&SecretString>) -> Result<(), DeploymentError> {
    connected(target, async |server| Ok(server.reconcile_users([(user, namespace, password.as_slice())]).await?)).await?;
    futures::future::OptionFuture::from(password.map(|password| login(target, user, password))).await.transpose().map(drop)
}

pub(crate) async fn login(target: ServiceTarget<'_>, user: &str, password: &SecretString) -> Result<(), DeploymentError> {
    let connect = async |port| Ok(Server::connect_as(port, (user, password), Ready::within().into()).await.map(drop)?);
    target.docker.with_loopback(target.stored.port(PORT)?, connect).await
}
