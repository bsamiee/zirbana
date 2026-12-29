use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use secrecy::SecretString;
use zirbana::app::process::{Probe, Ready};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_valkey::container::{Container, DATA, Engine, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Grant, PORT, Scope, Server, ValkeyError};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;
use crate::state::record::{Authority, InstanceRecord};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(crate) const fn software(engine: ServiceEngine) -> Option<Engine> {
    match engine {
        ServiceEngine::Valkey => Some(Engine::Valkey),
        ServiceEngine::Redis => Some(Engine::Redis),
        ServiceEngine::Cloudflared | ServiceEngine::Postgres | ServiceEngine::Rustfs | ServiceEngine::Seaweedfs | ServiceEngine::Traefik | ServiceEngine::Zitadel => None,
    }
}

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(
    engine: Engine,
    category: ServiceKind,
    memory: Option<Size>,
    settings: &BTreeMap<String, SettingValue>,
    stored: InstanceRecord<'_>,
) -> Result<ServiceContainer, crate::RecordError> {
    let storage = if interface(category).keeps_data { Storage::Durable } else { Storage::Cache };
    let administrator = stored.administrator(ADMINISTRATOR)?;
    let former_administrator = stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login);
    let settings = settings.iter().map(|(name, value)| {
        (name.clone(), match value {
            SettingValue::Boolean(true) => "yes".to_owned(),
            SettingValue::Boolean(false) => "no".to_owned(),
            SettingValue::Text(_) | SettingValue::Integer(_) => value.to_string(),
        })
    });
    let server = ServerConfig { engine, storage, max_memory: memory.map(|Size(bytes)| bytes), administrator, former_administrator, settings: settings.collect() };
    let (port, ready) = ready(engine);
    Ok(ServiceContainer { command: server.command(), uploads: server.uploads().into(), volume: Some(DATA), port, ready, .. })
}

pub(crate) fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    let engine = target.stored.ownership()?.engine;
    let software = software(engine).ok_or_else(|| DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} holds no keys") })?;
    Ok(Container { docker: target.docker, namespace: &target.project.namespace, name: container, engine: software })
}

// --- [SESSIONS]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    session(target, target.stored.administrator(ADMINISTRATOR)?, work).await
}

pub(crate) async fn sign_in(target: ServiceTarget<'_>, login: (&str, &SecretString)) -> Result<(), DeploymentError> { session(target, login, async |_| Ok(())).await }

async fn session<T>(target: ServiceTarget<'_>, login: (&str, &SecretString), work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let container = target.container();
    server(target, &container)?.connected(login, Ready::within().into(), work).await
}

// --- [LOGINS]

pub(super) async fn reconcile<'request>(target: ServiceTarget<'request>, requests: &'request [ShareRequest<'_>], retires: bool) -> Result<BTreeMap<&'request str, DeploymentError>, DeploymentError> {
    let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
    let namespaces = target.shares(requests);
    let credentials = &target.stored.instance.credentials;
    let logins = namespaces.iter().flat_map(|&namespace| {
        let current = target.stored.login(namespace).map_err(|missing| (namespace, missing));
        let previous = credentials.overlapping_logins.get(namespace).map(|login| Ok((login.user.as_str(), &login.password)));
        core::iter::once(current).chain(previous).map_ok(move |(user, password)| (user, namespace, password))
    });
    let (logins, unrecorded): (Vec<_>, Vec<_>) = logins.partition_result();
    let users = logins.iter().map(|&(user, namespace, _)| (user, namespace)).collect::<BTreeMap<_, _>>();
    let (active, inactive): (Vec<_>, Vec<_>) = logins.into_iter().partition(|(_, namespace, _)| requested.contains(namespace));
    let owned = target.stored.instance.ownership.iter().filter(|_| retires).flat_map(|ownership| ownership.shares.keys()).map(String::as_str);
    let changes = Changes {
        grants: active.into_iter().map(|(user, namespace, password)| Grant { user, scope: Scope::Namespace { name: namespace, access: Access::Write }, passwords: vec![password] }).collect(),
        revoked_users: inactive.into_iter().map(|(user, ..)| user).collect(),
        retired_namespaces: owned.chain(namespaces.iter().copied()).filter(|namespace| !requested.contains(namespace)).collect(),
        ..
    };
    let failures = connected(target, async |server| Ok(server.reconcile(&changes).await.err())).await?;
    let (refused, unowned): (Vec<_>, Vec<_>) = failures.into_iter().flatten().partition_map(|failure| {
        let namespace = if let ValkeyError::Command { user: Some(user), .. } = &failure { users.get(user.as_str()).copied() } else { None };
        match namespace {
            Some(namespace) => Either::Left((namespace, DeploymentError::from(failure))),
            None => Either::Right(DeploymentError::from(failure)),
        }
    });
    let refused = unrecorded.into_iter().map(|(namespace, missing)| (namespace, DeploymentError::from(missing))).chain(refused);
    match unowned.as_slice() {
        [] => Ok(refused.into_group_map().into_iter().filter_map(|(namespace, failures)| Some((namespace, DeploymentError::all(failures).err()?))).collect()),
        [_, ..] => DeploymentError::all(unowned.into_iter().chain(refused.map(|(_, failure)| failure))).map(|()| BTreeMap::new()),
    }
}

pub(crate) async fn change(target: ServiceTarget<'_>, changes: &Changes<'_>) -> Result<(), DeploymentError> { connected(target, async |server| Ok(server.reconcile(changes).await?)).await }

pub(crate) async fn issue(target: ServiceTarget<'_>, namespace: &str, login: (&str, &SecretString)) -> Result<(), DeploymentError> {
    let grants = vec![Grant { user: login.0, scope: Scope::Namespace { name: namespace, access: Access::Write }, passwords: vec![login.1] }];
    change(target, &Changes { grants, .. }).await?;
    sign_in(target, login).await
}
