use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use secrecy::SecretString;
use tokio::fs::File;
use tokio::net::TcpStream;
use zirbana::app::process::{Probe, Ready};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_placement::catalog::interface;
use zirbana_valkey::container::{DATA, Dataset, Engine, ServerConfig, Storage, administration};
use zirbana_valkey::{ADMINISTRATOR, PORT, Server, copy_dataset};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;
use crate::record::{Authority, InstanceRecord};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(
    engine: Engine,
    category: ServiceKind,
    memory: Option<Size>,
    settings: &BTreeMap<String, SettingValue>,
    stored: InstanceRecord<'_>,
) -> Result<ServiceContainer, crate::RecordError> {
    let (user, password) = stored.administrator(ADMINISTRATOR)?;
    let storage = if interface(category).keeps_data { Storage::Durable } else { Storage::Cache };
    let server = ServerConfig { engine, storage, max_memory: memory.map(|Size(bytes)| bytes), administrator: password };
    let (port, ready) = ready(engine);
    let command = server.command(settings.iter().map(|(name, value)| {
        (name.as_str(), match value {
            SettingValue::Boolean(true) => "yes".to_owned(),
            SettingValue::Boolean(false) => "no".to_owned(),
            SettingValue::Text(_) | SettingValue::Integer(_) => value.to_string(),
        })
    }));
    let former = stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login);
    Ok(ServiceContainer { command, uploads: administration((user, password), former).into(), volume: Some(DATA), port, ready, .. })
}

// --- [ADMINISTRATION]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let login = target.stored.administrator(ADMINISTRATOR)?;
    let connecting = async |port| work(Server::connect(port, login, Ready::within().into()).await?).await;
    target.docker.with_loopback(target.stored.port(PORT)?, connecting).await
}

pub(crate) async fn copy(target: ServiceTarget<'_>, engine: Engine, output: &mut File) -> Result<Dataset, DeploymentError> {
    let login = target.stored.administrator(ADMINISTRATOR)?;
    let copying = async |port: NonZero<u16>| {
        let captured = Server::connect(port, login, Ready::within().into()).await?.statistics().await?.time;
        copy_dataset(TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?, login, output).await?;
        Ok::<_, DeploymentError>(captured)
    };
    let captured = target.docker.with_loopback(target.stored.port(PORT)?, copying).await?;
    Ok(Dataset { engine, captured, image: target.docker.image_of(&target.container()).await?.portable() })
}

// --- [LOGINS]

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>], retires: bool) -> Result<Vec<DeploymentError>, DeploymentError> {
    let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
    let namespaces = target.shares(requests);
    let credentials = &target.stored.instance.credentials;
    let users = namespaces.iter().flat_map(|&namespace| {
        let current = target.stored.login(namespace).map_err(DeploymentError::from);
        let previous = credentials.overlapping_logins.get(namespace).map(|login| Ok((login.user.as_str(), &login.password)));
        let active = requested.contains(namespace);
        core::iter::once(current).chain(previous).map(move |login| login.map(|(user, password)| (user, namespace, active.then_some(password))))
    });
    let (users, unrecorded): (Vec<_>, Vec<_>) = users.partition_result();
    let refused = connected(target, async |server| {
        let logins = users.iter().map(|(user, namespace, password)| (*user, *namespace, password.as_slice()));
        let held = target.stored.instance.ownership.iter().filter(|_| retires).flat_map(|ownership| ownership.shares.keys()).map(String::as_str);
        let removed = namespaces.difference(&requested).copied().chain(held.filter(|namespace| !requested.contains(namespace) && !namespaces.contains(namespace)));
        Ok(server.reconcile(logins, removed).await.err())
    })
    .await?;
    Ok(unrecorded.into_iter().chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}

pub(crate) async fn rotate(target: ServiceTarget<'_>, user: &str, namespace: &str, password: Option<&SecretString>) -> Result<(), DeploymentError> {
    connected(target, async |server| Ok(server.reconcile([(user, namespace, password.as_slice())], []).await?)).await?;
    futures::future::OptionFuture::from(password.map(|password| login(target, user, password))).await.transpose().map(drop)
}

pub(crate) async fn login(target: ServiceTarget<'_>, user: &str, password: &SecretString) -> Result<(), DeploymentError> {
    let connect = async |port| Ok(Server::connect(port, (user, password), Ready::within().into()).await.map(drop)?);
    target.docker.with_loopback(target.stored.port(PORT)?, connect).await
}
