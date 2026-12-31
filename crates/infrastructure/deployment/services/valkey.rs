use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Probed, Ready};
use zirbana::grant;
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_certificates::Certificate;
use zirbana_docker::ContainerSpec;
use zirbana_placement::catalog::interface;
use zirbana_registry::PinnedImage;
use zirbana_state::exchange::Task;
use zirbana_valkey::container::{self, Container, ServerConfig, Storage};
use zirbana_valkey::{Access, Changes, Engine, Grant, Login, PORT, Scope, Server, ValkeyError};

use super::{ServiceTarget, Settled, ShareRequest};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Credential};
use crate::state::logins::PasswordLogin;
use crate::state::record::{self, InstanceRecord};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct KeyValueServer<'target> {
    pub(crate) target: ServiceTarget<'target>,
    name: String,
    pub(crate) engine: Engine,
}

impl KeyValueServer<'_> {
    pub(crate) fn container(&self) -> Container<'_> { Container { docker: self.target.docker, name: &self.name, engine: self.engine } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Probed<Ready>) { (PORT, Probe::Exec(engine.ready()).into()) }

pub(super) fn container(
    target: ServiceTarget<'_>,
    (engine, category): (Engine, ServiceKind),
    image: PinnedImage,
    memory: Option<Size>,
    volume: Option<String>,
    certificate: Option<&Certificate>,
) -> Result<ContainerSpec, DeploymentError> {
    let ServiceTarget { docker, stored } = target;
    let settings = stored.instance.startup.iter().map(|(option, value)| {
        (option.clone(), match value {
            SettingValue::Boolean(true) => "yes".to_owned(),
            SettingValue::Boolean(false) => "no".to_owned(),
            SettingValue::Text(_) | SettingValue::Integer(_) => value.to_string(),
        })
    });
    let issued = certificate.map(|Certificate { chain, key, .. }| (chain, SecretString::from(key.expose_secret())));
    let config = ServerConfig {
        engine,
        storage: if interface(category).keeps_data { Storage::Durable { volume } } else { Storage::Cache },
        max_memory: memory.map(|Size(bytes)| bytes),
        administrator: stored.administrator()?.into(),
        former_administrator: stored.instance.administrator.as_ref().and_then(|login| login.overlapping()?.try_as_password_ref()).map(Login::from),
        certificate: issued.as_ref().map(|(chain, key)| container::Certificate { chain, key }),
        settings: settings.collect(),
    };
    let container = config.container(&docker.project, stored.name.as_ref(), image, Some(stored.port(PORT)?));
    container.map_err(|taken| DeploymentError::refused(stored.name, taken))
}

pub(crate) fn server(target: ServiceTarget<'_>) -> Result<KeyValueServer<'_>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::KeyValue(engine) => Ok(KeyValueServer { target, name: target.container(), engine: *engine }),
        engine => Err(DeploymentError::refused(target.stored.name, format!("{engine} holds no keys"))),
    }
}

// --- [SESSIONS]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    server(target)?.container().connected(target.stored.administrator()?.into(), Ready::within().into(), work).await
}

// --- [LOGINS]

pub(super) async fn settle(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>], state: &Snapshot, leaving: BTreeSet<&str>, tasks: &[Task<Backends>]) -> Result<Settled, DeploymentError> {
    let selected = requests.iter().filter(|request| request.is_selected).map(|request| (request.share.native_name.as_str(), true));
    let own = selected.chain(leaving.iter().map(|&namespace| (namespace, false))).flat_map(|(namespace, stays)| {
        let current = target.stored.login(namespace).map_err(|missing| (namespace, missing));
        let former = target.stored.instance.logins.get(namespace).and_then(|login| login.overlapping()?.try_as_password_ref()).map(Ok);
        let logins = iter::once(current).chain(former).filter(move |login| stays || login.is_ok());
        logins.map_ok(move |PasswordLogin { user, password }| (user.as_str(), (namespace, stays.then(|| Grant { scope: writer(namespace), passwords: nev![&**password] }))))
    });
    let (own, unrecorded): (Vec<_>, Vec<_>) = own.partition_result();
    let lent = target.lent(state, tasks).filter_map(|(object, credential, access)| {
        let Credential::KeyValue(PasswordLogin { user, password }) = credential else { return None };
        let granted = |access| Grant { scope: Scope::Namespace { name: &object.share, access }, passwords: nev![&**password] };
        let grant = access.map(|access| match access {
            grant::Access::Read => granted(Access::Read),
            grant::Access::Write => granted(Access::Write),
        });
        Some((user.as_str(), (user.as_str(), grant)))
    });
    let logins = own.into_iter().chain(lent).collect::<BTreeMap<_, _>>();
    let users = logins.iter().map(|(&user, (_, grant))| (user, grant.clone())).collect();
    let refusal = connected(target, async |server| Ok(server.reconcile(&Changes { users, retired_namespaces: leaving, .. }).await.err())).await?;
    let (refused, failures): (Vec<_>, Vec<_>) = refusal.into_iter().flat_map(NEVec::<ValkeyError>::from).partition_map(|failure| match failure.user().and_then(|user| logins.get(user)) {
        Some(&(login, _)) => Either::Left((login, failure.into())),
        None => Either::Right(failure.into()),
    });
    let refused = unrecorded.into_iter().chain(refused).into_grouping_map().reduce(|first: DeploymentError, _, other| first.beside(other));
    Ok(Settled { refused: refused.into_iter().map(|(login, failure)| (login.to_owned(), failure)).collect(), failures, .. })
}

pub(crate) async fn change(target: ServiceTarget<'_>, changes: &Changes<'_>) -> Result<(), DeploymentError> { connected(target, async |server| Ok(server.reconcile(changes).await?)).await }

pub(crate) async fn issue(target: ServiceTarget<'_>, namespace: &str, login: Login<'_>) -> Result<(), DeploymentError> {
    Ok(server(target)?.container().issue(target.stored.administrator()?.into(), login, writer(namespace), Ready::within().into()).await?)
}

pub(crate) fn grants<'record>(stored: InstanceRecord<'record>, namespaces: impl IntoIterator<Item = &'record str>) -> BTreeMap<&'record str, Grant<'record>> {
    let logins = namespaces.into_iter().filter_map(|namespace| Some((namespace, stored.login(namespace).ok()?)));
    logins.map(|(namespace, PasswordLogin { user, password })| (user.as_str(), Grant { scope: writer(namespace), passwords: nev![&**password] })).collect()
}

const fn writer(namespace: &str) -> Scope<'_> { Scope::Namespace { name: namespace, access: Access::Write } }
