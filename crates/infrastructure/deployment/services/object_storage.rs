use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready};
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_accounts::{Refusal, Scope, aws_sdk::AccessKey};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_object_storage::container::{Container, Credentials, DATA, ServerConfig, Startup};
use zirbana_object_storage::tenants::{Engine, Grant, Server, Tenancy, Tenant};
use zirbana_placement::catalog::{Generated, ServiceEngine, ports};
use zirbana_placement::services::ShareKind;
use zirbana_service_manager::supervision::Stop;

use super::{ServiceTarget, ShareRequest, bucket_spec, containers::ServiceContainer};
use crate::state::record::{Authority, InstanceRecord, draw};
use crate::{DeploymentError, RecordError};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

fn software(engine: ServiceEngine) -> Option<(Engine, NonZero<u16>)> {
    let implementation = match engine {
        ServiceEngine::Seaweedfs => Engine::Seaweedfs,
        ServiceEngine::Rustfs => Engine::Rustfs,
        ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => return None,
    };
    Some((implementation, *ports(engine).first()?))
}

pub(super) fn ready(engine: ServiceEngine) -> Option<(NonZero<u16>, Ready<NonZero<u16>>)> {
    let (engine, port) = software(engine)?;
    Some((port, Ready { probe: Probe::Exec(engine.healthcheck(port)), .. }))
}

pub(super) fn container(engine: ServiceEngine, memory: Option<Size>, settings: &BTreeMap<String, SettingValue>, stored: InstanceRecord<'_>) -> Result<Option<ServiceContainer>, RecordError> {
    let Some((software, port)) = software(engine) else { return Ok(None) };
    let config = ServerConfig {
        engine: software,
        administrator: administrator(stored)?,
        former_administrator: match stored.instance.credentials.former_administrator.as_ref() {
            Some(Authority::Bucket(key)) => Some(key.access()),
            Some(Authority::Login(_)) | None => None,
        },
        encryption_key: stored.secret(Generated::KeyEncryptionKey)?,
        port,
        memory: memory.map(|Size(bytes)| bytes),
        stop_timeout: Stop::GRACE,
        settings: settings.iter().map(|(name, value)| (name.clone(), value.to_string())).collect(),
        ..
    };
    let Startup { command, environment, uploads } = config.startup();
    Ok(Some(ServiceContainer { command, env: environment, uploads, volume: Some(DATA), port, ready: Ready { probe: Probe::Exec(software.healthcheck(port)), .. } }))
}

// --- [ADMINISTRATION]

fn access_key<'stored>(read: impl Fn(Generated) -> Result<&'stored SecretString, RecordError>) -> Result<AccessKey<'stored>, RecordError> {
    Ok(AccessKey { id: read(Generated::AccessKeyId)?.expose_secret(), secret: read(Generated::SecretAccessKey)?.expose_secret(), session_token: None })
}

fn administrator(stored: InstanceRecord<'_>) -> Result<AccessKey<'_>, RecordError> { access_key(|word| stored.secret(word)) }

fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    let engine = target.stored.ownership()?.engine;
    let (software, port) = software(engine).ok_or_else(|| DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") })?;
    Ok(Container { docker: target.docker, namespace: &target.project.namespace, name: container, engine: software, proxy: Some(target.stored.port(port)?) })
}

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    server(target, &target.container())?.connected(administrator(target.stored)?, Ready::within().into(), work).await
}

pub(super) async fn recover(docker: &Docker, project: &Project, engine: ServiceEngine, unit: &str) -> Result<BTreeMap<Generated, SecretString>, DeploymentError> {
    let (engine, _) = software(engine).ok_or_else(|| DockerError::Missing { subject: unit.to_owned() })?;
    let Credentials { encryption_key, administrator } = Container { docker, namespace: &project.namespace, name: unit, engine, .. }.credentials().await?;
    let (id, secret) =
        administrator.map_or_else(|| (draw(Generated::AccessKeyId, &mut UnwrapErr(SysRng)), draw(Generated::SecretAccessKey, &mut UnwrapErr(SysRng))), |(id, secret)| (id.into(), secret));
    Ok([(Generated::KeyEncryptionKey, encryption_key), (Generated::AccessKeyId, id), (Generated::SecretAccessKey, secret)].into())
}

pub(crate) async fn rotate_administrator(target: ServiceTarget<'_>, former: AccessKey<'_>, next: AccessKey<'_>, retiring: bool) -> Result<(), DeploymentError> {
    let (container, within) = (target.container(), Ready::within().into());
    let server = server(target, &container)?;
    let changed = if retiring { server.retire_administrator(next, former, within).await } else { server.issue_administrator(former, next, within).await };
    Ok(changed?)
}

// --- [BUCKETS]

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.storage().bucket_names().await?.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> {
    connected(target, async |server| {
        let tenants = server.observe([Tenancy::from(name)], target.bound).await?;
        let withdrawn = tenants.into_iter().map(|(tenancy, tenant)| Ok((tenancy, Tenant { bucket: None, ..tenant? }.plan(tenancy, None)?)));
        let withdrawn = withdrawn.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        DeploymentError::all(server.apply(&withdrawn, target.bound).await.into_values().map(|(_, refused)| refused.into()))?;
        server.storage().empty(name).await?;
        Ok(server.storage().delete_bucket(name).await?)
    })
    .await
}

pub(crate) async fn rotate(target: ServiceTarget<'_>, tenancy: Tenancy<'_>, key: AccessKey<'_>, former: Option<&str>, dormant: bool) -> Result<(), DeploymentError> {
    connected(target, async |server| {
        let rotated = server.rotate(tenancy, key, former).await?;
        (rotated || dormant).ok_or_else(|| server.storage().provider().refuse(tenancy.user, Refusal::Absent).into())
    })
    .await
}

pub(super) async fn reconcile<'request>(target: ServiceTarget<'request>, requests: &'request [ShareRequest<'_>], retires: bool) -> Result<BTreeMap<&'request str, DeploymentError>, DeploymentError> {
    let ownership = target.stored.ownership()?;
    server(target, &target.container())?.bootstrap(administrator(target.stored)?, Ready::within().into()).await?;
    let desired = requests.iter().filter(|request| request.is_selected).filter_map(|request| {
        let ShareKind::Bucket(policy) = &request.share.kind else { return None };
        Some((request.share.native_name.as_str(), (request.share, bucket_spec(policy))))
    });
    let desired = desired.collect::<BTreeMap<_, _>>();
    connected(target, async |server| {
        let mut users = target.shares(requests);
        if retires {
            let declared = requests.iter().map(|request| &request.share.native_name).collect::<BTreeSet<_>>();
            users.extend(ownership.shares.keys().filter(|name| !declared.contains(name)).map(String::as_str));
        }
        let tenancies = users
            .into_iter()
            .filter(|user| !target.stored.instance.credentials.revoked.contains(*user))
            .map(|user| desired.get(user).map_or_else(|| user.into(), |(share, _)| Tenancy { user, bucket: share.object() }));
        let (changes, refused): (BTreeMap<_, _>, Vec<_>) = server.observe(tenancies, target.bound).await?.into_iter().partition_map(|(tenancy, observed)| {
            let changes = observed.map_err(DeploymentError::from).and_then(|mut tenant| {
                let grant = match desired.get(tenancy.user) {
                    Some((share, _)) if tenant.bucket.is_none() && share.origin.id().is_some() => return Err(server.storage().provider().refuse(tenancy.bucket, Refusal::Absent).into()),
                    Some((share, spec)) => Some(Grant {
                        key: access_key(|word| target.stored.credential(tenancy.user, word))?,
                        former: target.stored.instance.credentials.overlapping_keys.get(tenancy.user).map(ExposeSecret::expose_secret),
                        spec,
                        manage_bucket: !share.is_read(),
                        ..
                    }),
                    None => {
                        tenant.bucket = tenant.bucket.filter(|_| ownership.shares.contains_key(tenancy.user));
                        None
                    }
                };
                Ok(tenant.plan(tenancy, grant)?)
            });
            match changes {
                Ok(changes) => Either::Left((tenancy, changes)),
                Err(refusal) => Either::Right((tenancy.user, refusal)),
            }
        });
        let mut failed = server.apply(&changes, target.bound).await;
        let failed = changes.keys().filter_map(|tenancy| {
            let (_, error) = failed.remove(tenancy)?;
            Some((tenancy.user, DeploymentError::from(error).during(format!("change bucket {}", tenancy.bucket))))
        });
        Ok(refused.into_iter().chain(failed).collect())
    })
    .await
}
