use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::nev;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready};
use zirbana::grant::{self, Terms};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_certificates::Certificate;
use zirbana_docker::ContainerSpec;
use zirbana_placement::catalog::interface;
use zirbana_registry::PinnedImage;
use zirbana_state::exchange::{Effect, Stage, Task};
use zirbana_valkey::container::{self, Container, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Engine, Grant, Login, PORT, Scope, Server, Subject, ValkeyError};

use super::containers::ServiceLifetime;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, ServedObject};
use crate::state::record::{self, Authority, InstanceRecord};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.ready()), .. }) }

pub(super) fn container(
    target: ServiceTarget<'_>,
    (engine, category): (Engine, ServiceKind),
    image: PinnedImage,
    memory: Option<Size>,
    lifetime: ServiceLifetime<'_>,
    certificate: Option<&Certificate>,
) -> Result<ContainerSpec, DeploymentError> {
    let ServiceTarget { project, stored, .. } = target;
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
        storage: if interface(category).keeps_data { Storage::Durable { volume: lifetime.volume(target.container()) } } else { Storage::Cache },
        max_memory: memory.map(|Size(bytes)| bytes),
        administrator: stored.administrator(ADMINISTRATOR)?.into(),
        former_administrator: stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login).map(Login::from),
        certificate: issued.as_ref().map(|(chain, key)| container::Certificate { chain, key }),
        settings: settings.collect(),
    };
    let container = config.container(project, stored.name.as_ref(), image, Some(stored.port(PORT)?));
    container.map_err(|taken| DeploymentError::Unsupported { target: stored.name.clone(), reason: taken.to_string() })
}

pub(crate) fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::KeyValue(engine) => Ok(Container { docker: target.docker, namespace: &target.project.namespace, name: container, engine: *engine }),
        engine => Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} holds no keys") }),
    }
}

// --- [SESSIONS]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    server(target, &target.container())?.connected(target.stored.administrator(ADMINISTRATOR)?.into(), Ready::within().into(), work).await
}

pub(crate) async fn sign_in(target: ServiceTarget<'_>, login: (&str, &SecretString)) -> Result<(), DeploymentError> {
    Ok(server(target, &target.container())?.sign_in(login.into(), Ready::within().into()).await?)
}

// --- [LOGINS]

pub(super) async fn reconcile<'request>(
    target: ServiceTarget<'request>,
    requests: &'request [ShareRequest<'_>],
    consumers: BTreeMap<&str, Grant<'_>>,
    retires: bool,
) -> Result<BTreeMap<&'request str, DeploymentError>, DeploymentError> {
    let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
    let namespaces = target.shares(requests);
    let logins = namespaces.iter().flat_map(|&namespace| {
        let current = target.stored.login(namespace).map_err(|missing| (namespace, DeploymentError::from(missing)));
        let previous = target.stored.instance.credentials.overlapping_logins.get(namespace).map(|login| Ok((login.user.as_str(), &login.password)));
        iter::once(current).chain(previous).map_ok(move |(user, password)| (user, (namespace, password)))
    });
    let (logins, unrecorded): (BTreeMap<_, _>, Vec<_>) = logins.partition_result();
    let users = logins.iter().map(|(&user, &(namespace, password))| (user, requested.contains(namespace).then(|| Grant { scope: writer(namespace), passwords: nev![password] })));
    let owned = target.stored.instance.ownership.iter().filter(|_| retires).flat_map(|ownership| ownership.shares.keys()).map(String::as_str);
    let retired_namespaces = owned.chain(namespaces.iter().copied()).filter(|namespace| !requested.contains(namespace)).collect();
    let others = consumers.keys().copied().collect::<BTreeSet<_>>();
    let changes = Changes { users: users.chain(consumers.into_iter().map(|(user, grant)| (user, Some(grant)))).collect(), retired_namespaces, .. };
    let failures = connected(target, async |server| Ok(server.reconcile(&changes).await.err())).await?;
    let own = failures.into_iter().flatten().filter(|failure| user(failure).is_none_or(|user| !others.contains(user)));
    let (refused, unowned): (Vec<_>, Vec<_>) = own.partition_map(|failure| match user(&failure).and_then(|user| logins.get(user)) {
        Some(&(namespace, _)) => Either::Left((namespace, DeploymentError::from(failure))),
        None => Either::Right(DeploymentError::from(failure)),
    });
    let refused = unrecorded.into_iter().chain(refused);
    match unowned.as_slice() {
        [] => Ok(refused.into_group_map().into_iter().filter_map(|(namespace, failures)| Some((namespace, DeploymentError::all(failures).err()?))).collect()),
        [_, ..] => DeploymentError::all(unowned.into_iter().chain(refused.map(|(_, failure)| failure))).map(|()| BTreeMap::new()),
    }
}

pub(crate) async fn change(target: ServiceTarget<'_>, changes: &Changes<'_>) -> Result<(), DeploymentError> {
    Ok(server(target, &target.container())?.reconcile(target.stored.administrator(ADMINISTRATOR)?.into(), Ready::within().into(), changes).await?)
}

pub(crate) async fn issue(target: ServiceTarget<'_>, namespace: &str, login: (&str, &SecretString)) -> Result<(), DeploymentError> {
    Ok(server(target, &target.container())?.issue(target.stored.administrator(ADMINISTRATOR)?.into(), login.into(), writer(namespace), Ready::within().into()).await?)
}

pub(crate) fn grants<'record>(stored: InstanceRecord<'record>, namespaces: impl IntoIterator<Item = &'record str>) -> BTreeMap<&'record str, Grant<'record>> {
    let logins = namespaces.into_iter().filter_map(|namespace| Some((namespace, stored.login(namespace).ok()?)));
    logins.map(|(namespace, (user, password))| (user, Grant { scope: writer(namespace), passwords: nev![password] })).collect()
}

fn user(failure: &ValkeyError) -> Option<&str> { if let ValkeyError::Command { subject: Some(Subject::User(user)), .. } = failure { Some(user) } else { None } }

const fn writer(namespace: &str) -> Scope<'_> { Scope::Namespace { name: namespace, access: Access::Write } }

// --- [CONSUMERS]

impl Snapshot {
    pub(super) fn lent_keys(&self, instance: &Name) -> BTreeMap<&str, Grant<'_>> {
        let standing = self.lent_logins(instance).filter(|(.., login)| login.stage != Stage::Ending);
        standing.filter_map(|(object, lease, login)| lent(object, &lease.terms, login.credential.as_ref()?)).collect()
    }
}

fn lent<'lent>(object: &'lent ServedObject, terms: &Terms, credential: &'lent Credential) -> Option<(&'lent str, Grant<'lent>)> {
    let (Content::KeyValue, Credential::KeyValue(login)) = (&object.content, credential) else { return None };
    let access = match terms.access {
        grant::Access::Read => Access::Read,
        grant::Access::Write => Access::Write,
    };
    Some((&login.user, Grant { scope: Scope::Namespace { name: &object.share, access }, passwords: nev![&login.password] }))
}

pub(crate) async fn lend(target: ServiceTarget<'_>, tasks: &[Task<Backends>]) -> Result<BTreeMap<String, DeploymentError>, DeploymentError> {
    let users = tasks.iter().map(|task| {
        let login = task.server.as_ref().zip(task.credential.as_ref()).and_then(|(object, credential)| lent(object, &task.terms, credential));
        let (user, grant) = login.ok_or_else(|| target.stored.missing(format!("login of `{}` to `{}`", task.consumer, task.object)))?;
        Ok((user, matches!(task.effect, Effect::Issue(_)).then_some(grant)))
    });
    let changes = Changes { users: users.collect::<Result<_, DeploymentError>>()?, .. };
    let failures = connected(target, async |server| Ok(server.reconcile(&changes).await.err())).await?;
    let (refused, others): (BTreeMap<_, _>, Vec<_>) = failures.into_iter().flatten().partition_map(|failure| match user(&failure).map(str::to_owned) {
        Some(user) => Either::Left((user, DeploymentError::from(failure))),
        None => Either::Right(DeploymentError::from(failure)),
    });
    DeploymentError::all(others).map(|()| refused)
}
