use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::nev;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready};
use zirbana::grant::{self, Terms};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_certificates::Certificate;
use zirbana_docker::ContainerSpec;
use zirbana_placement::catalog::interface;
use zirbana_registry::PinnedImage;
use zirbana_state::exchange::{Effect, Task};
use zirbana_valkey::container::{self, Container, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Engine, Grant, Login, PORT, Scope, Server, Subject, ValkeyError};

use super::containers::ServiceLifetime;
use super::{ServiceTarget, Settled, ShareRequest};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, ServedObject};
use crate::state::record::{self, InstanceRecord};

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
        storage: if interface(category).keeps_data { Storage::Durable { volume: lifetime.volume(target.container()) } } else { Storage::Cache },
        max_memory: memory.map(|Size(bytes)| bytes),
        administrator: stored.administrator(ADMINISTRATOR)?.into(),
        former_administrator: stored.instance.credentials.former_administrator.as_ref().map(Login::from),
        certificate: issued.as_ref().map(|(chain, key)| container::Certificate { chain, key }),
        settings: settings.collect(),
    };
    let container = config.container(&docker.project, stored.name.as_ref(), image, Some(stored.port(PORT)?));
    container.map_err(|taken| DeploymentError::Unsupported { target: stored.name.clone(), reason: taken.to_string() })
}

pub(crate) fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::KeyValue(engine) => Ok(Container { docker: target.docker, name: container, engine: *engine }),
        engine => Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} holds no keys") }),
    }
}

// --- [SESSIONS]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    server(target, &target.container())?.connected(target.stored.administrator(ADMINISTRATOR)?.into(), Ready::within().into(), work).await
}

// --- [LOGINS]

async fn settle(target: ServiceTarget<'_>, changes: &Changes<'_>) -> Result<(Vec<(String, DeploymentError)>, Vec<DeploymentError>), DeploymentError> {
    let failures = connected(target, async |server| Ok(server.reconcile(changes).await.err())).await?;
    let attributed = failures.into_iter().flatten().partition_map(|failure| match &failure {
        ValkeyError::Command { subject: Some(Subject::User(user)), .. } => Either::Left((user.clone(), failure.into())),
        _ => Either::Right(failure.into()),
    });
    Ok(attributed)
}

pub(super) async fn reconcile<'request>(
    target: ServiceTarget<'request>,
    requests: &'request [ShareRequest<'_>],
    state: &'request Snapshot,
    leaving: BTreeSet<&'request str>,
) -> Result<Settled<'request>, DeploymentError> {
    let consumers = state.lent_logins(target.stored.name).filter_map(|(object, lease, login)| lent(object, &lease.terms, login.credential.as_ref()?)).collect::<BTreeMap<_, _>>();
    let is_leaving = |namespace: &str| leaving.contains(namespace);
    let named = requests.iter().filter(|request| request.is_selected).map(|request| request.share.native_name.as_str()).chain(leaving.iter().copied());
    let logins = named.flat_map(|namespace| {
        let current = target.stored.login(namespace).map_err(|missing| (namespace, DeploymentError::from(missing)));
        let former = target.stored.instance.credentials.overlapping_logins.get(namespace).map(|login| Ok((login.user.as_str(), &login.password)));
        iter::once(current).chain(former).filter(move |login| login.is_ok() || !is_leaving(namespace)).map_ok(move |(user, password)| (user, (namespace, password)))
    });
    let (logins, unrecorded): (BTreeMap<_, _>, Vec<_>) = logins.partition_result();
    let users = logins.iter().map(|(&user, &(namespace, password))| (user, (!is_leaving(namespace)).then(|| Grant { scope: writer(namespace), passwords: nev![password] })));
    let others = consumers.keys().copied().collect::<BTreeSet<_>>();
    let users = users.chain(consumers.into_iter().map(|(user, grant)| (user, Some(grant)))).collect();
    let (failed, unnamed) = settle(target, &Changes { users, retired_namespaces: leaving, .. }).await?;
    let own = failed.into_iter().filter(|(user, _)| !others.contains(user.as_str()));
    let (refused, unowned): (Vec<_>, Vec<_>) = own.partition_map(|(user, failure)| match logins.get(user.as_str()) {
        Some(&(namespace, _)) => Either::Left((namespace, failure)),
        None => Either::Right(failure),
    });
    let refused = unrecorded.into_iter().chain(refused);
    if unowned.is_empty() && unnamed.is_empty() {
        let refused = refused.into_group_map().into_iter().filter_map(|(namespace, failures)| Some((namespace, DeploymentError::all(failures).err()?)));
        return Ok(Settled { refused: refused.collect(), ..Settled::default() });
    }
    DeploymentError::all(unnamed.into_iter().chain(unowned).chain(refused.map(|(_, failure)| failure))).map(|()| Settled::default())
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

const fn writer(namespace: &str) -> Scope<'_> { Scope::Namespace { name: namespace, access: Access::Write } }

// --- [CONSUMERS]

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
    let (refused, others) = settle(target, &Changes { users: users.collect::<Result<_, DeploymentError>>()?, .. }).await?;
    DeploymentError::all(others).map(|()| refused.into_iter().collect())
}
