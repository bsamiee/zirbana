use core::{net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyArrayExt, NonEmptyIterator, nev};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready};
use zirbana::quantities::Size;
use zirbana::values::SettingValue;
use zirbana_accounts::{Provider, Refusal, aws_sdk::AccessKey};
use zirbana_docker::{
    DockerError,
    containers::{
        exec::Limits,
        files::{Upload, UploadChange},
    },
};
use zirbana_object_storage::tenants::{Engine, Grant, Server, Tenancy, rustfs, seaweedfs};
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine, ports};
use zirbana_placement::services::ShareKind;
use zirbana_service_manager::supervision::Stop;

use super::{ServiceTarget, ShareRequest, bucket_spec, containers::ServiceContainer};
use crate::record::{Authority, InstanceRecord, draw};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const ADMINISTRATOR: &str = "Administrator";
const ADMINISTRATORS: &str = "/etc/seaweedfs/administrators.json";
const ROOT_PASSWORD: &str = "/etc/rustfs/root-password";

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

const fn encryption_key(engine: Engine) -> &'static str {
    match engine {
        Engine::Seaweedfs => "WEED_S3_SSE_KEY",
        Engine::Rustfs => "RUSTFS_SSE_S3_MASTER_KEY",
    }
}

pub(super) async fn recover(
    docker: &zirbana_docker::Docker,
    project: &zirbana_docker::Project,
    engine: ServiceEngine,
    unit: &str,
    environment: &[String],
) -> Result<BTreeMap<Generated, SecretString>, DeploymentError> {
    let (engine, _) = software(engine).ok_or_else(|| DockerError::Missing { subject: unit.to_owned() })?;
    let variable = encryption_key(engine);
    let encryption = environment
        .iter()
        .filter_map(|word| word.split_once('='))
        .find_map(|(name, value)| (name == variable && !value.is_empty()).then_some(value))
        .ok_or_else(|| DockerError::Missing { subject: format!("the encryption key of {unit}") })?;
    let path = match engine {
        Engine::Seaweedfs => ADMINISTRATORS,
        Engine::Rustfs => ROOT_PASSWORD,
    };
    let unavailable = || DockerError::Missing { subject: format!("the administrator file of {unit}") };
    let bytes = docker.read_file(&project.namespace, unit, path, Limits { .. }).await?.filter(|file| !file.is_empty()).ok_or_else(unavailable)?;
    let (id, secret) = match engine {
        Engine::Seaweedfs => {
            let mut json = serde_json::Deserializer::from_slice(&bytes);
            let config = serde_path_to_error::deserialize(&mut json)?;
            json.end()?;
            let active = seaweedfs::administrator(&config, ADMINISTRATOR).ok_or_else(unavailable)?;
            (active.id.into(), active.secret.into())
        }
        Engine::Rustfs => (draw(Generated::AccessKeyId, &mut UnwrapErr(SysRng)), draw(Generated::SecretAccessKey, &mut UnwrapErr(SysRng))),
    };
    Ok([(Generated::KeyEncryptionKey, encryption.into()), (Generated::AccessKeyId, id), (Generated::SecretAccessKey, secret)].into())
}

pub(super) fn container(engine: ServiceEngine, memory: Option<Size>, stated: &BTreeMap<String, SettingValue>, stored: InstanceRecord<'_>) -> Result<Option<ServiceContainer>, RecordError> {
    let Some((software, port)) = software(engine) else { return Ok(None) };
    let ready = Ready { probe: Probe::Exec(software.healthcheck(port)), .. };
    let data = "/data";
    let (command, settings, upload) = match software {
        Engine::Seaweedfs => (
            [
                "mini",
                &format!("-dir={data}"),
                "-ip=127.0.0.1",
                &format!("-s3.port={port}"),
                &format!("-s3.config={ADMINISTRATORS}"),
                "-master.telemetry=false",
                "-webdav=false",
                "-admin.ui=false",
                "-admin.port.legacy=0",
                "-s3.port.iceberg=0",
                "-s3.port.lance=0",
                "-s3.autoCreateBucket=false",
                "-s3.allowedOrigins=",
                "-s3.iam.readOnly=false",
            ]
            .map(str::to_owned)
            .into_nonempty_vec(),
            Vec::from_iter(memory.map(|Size(bytes)| ("GOMEMLIMIT", bytes.to_string()))),
            {
                let access = access_key(|word| stored.secret(word))?;
                let former = match stored.instance.credentials.former_administrator.as_ref() {
                    Some(Authority::Bucket(held)) => Some(held.access()),
                    Some(Authority::Login(_)) | None => None,
                };
                administrator_upload(access, former)
            },
        ),
        Engine::Rustfs => (
            nev!["rustfs".to_owned()],
            vec![
                ("RUSTFS_ACCESS_KEY", ADMINISTRATOR.to_owned()),
                ("RUSTFS_SECRET_KEY_FILE", ROOT_PASSWORD.to_owned()),
                ("RUSTFS_VOLUMES", data.to_owned()),
                ("RUSTFS_ADDRESS", format!(":{port}")),
                ("RUSTFS_CONSOLE_ENABLE", "false".to_owned()),
                ("RUSTFS_CHECK_UPDATE", "false".to_owned()),
                ("RUSTFS_OBS_LOG_DIRECTORY", String::new()),
                ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", (Stop::GRACE.as_secs() / 2).to_string()),
            ],
            Upload {
                path: ROOT_PASSWORD.to_owned(),
                bytes: draw(Generated::SecretAccessKey, &mut UnwrapErr(SysRng)).expose_secret().as_bytes().to_vec().into(),
                uid: 10001,
                on_change: UploadChange::Keep,
                ..
            },
        ),
    };
    let secured = core::iter::once((encryption_key(software).to_owned(), stored.secret(Generated::KeyEncryptionKey)?.clone()));
    let environment = stated.iter().filter(|_| matches!(software, Engine::Rustfs)).map(|(variable, value)| (variable.clone(), value.to_string().into()));
    let flags = stated.iter().filter(|_| matches!(software, Engine::Seaweedfs)).map(|(name, value)| format!("-{name}={value}"));
    let command = command.into_nonempty_iter().chain(flags).collect();
    let env = secured.chain(settings.into_iter().map(|(variable, value)| (variable.to_owned(), value.into()))).chain(environment).collect();
    Ok(Some(ServiceContainer { command, env, uploads: vec![upload], volume: Some(data), port, ready, .. }))
}

// --- [ADMINISTRATION]

fn access_key<'stored>(read: impl Fn(Generated) -> Result<&'stored SecretString, RecordError>) -> Result<AccessKey<'stored>, RecordError> {
    Ok(AccessKey { id: read(Generated::AccessKeyId)?.expose_secret(), secret: read(Generated::SecretAccessKey)?.expose_secret(), session_token: None })
}

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    connect_as(target, access_key(|word| target.stored.secret(word))?, work).await
}

async fn connect_as<T>(target: ServiceTarget<'_>, administrator: AccessKey<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let engine = target.stored.ownership()?.engine;
    let unsupported = || DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") };
    let (software, port) = software(engine).ok_or_else(unsupported)?;
    let connecting = async |published| work(Server::connect(software, &format!("http://{}:{published}", Ipv4Addr::LOCALHOST), REGION, administrator, Ready::within().into())).await;
    target.docker.with_loopback(target.stored.port(port)?, connecting).await
}

fn administrator_upload<'key>(next: AccessKey<'key>, former: Option<AccessKey<'key>>) -> Upload {
    let document = seaweedfs::administrators(ADMINISTRATOR, core::iter::once(next).chain(former));
    Upload { path: ADMINISTRATORS.to_owned(), uid: 1000, bytes: document.into(), on_change: UploadChange::Keep, .. }
}

pub(crate) fn has_administrator_file(container: &bollard::models::ContainerInspectResponse) -> bool {
    container.config.as_ref().is_some_and(|config| {
        config.cmd.iter().flatten().any(|word| word.strip_prefix("-s3.config=") == Some(ADMINISTRATORS))
            || config.env.iter().flatten().any(|word| word.strip_prefix("RUSTFS_SECRET_KEY_FILE=") == Some(ROOT_PASSWORD))
    })
}

async fn service_account(target: ServiceTarget<'_>, next: AccessKey<'_>, retire: Option<&str>) -> Result<(), DeploymentError> {
    let bytes =
        target.docker.read_file(&target.project.namespace, &target.container(), ROOT_PASSWORD, Limits { .. }).await?.ok_or_else(|| DockerError::Missing { subject: ROOT_PASSWORD.to_owned() })?;
    let root = AccessKey { id: ADMINISTRATOR, secret: str::from_utf8(&bytes).map_err(std::io::Error::other)?, session_token: None };
    connect_as(target, root, async |server| Ok(rustfs::rotate_service_account(server.storage(), root.id, next, retire).await?)).await
}

pub(crate) async fn rotate_administrator(target: ServiceTarget<'_>, former: AccessKey<'_>, next: AccessKey<'_>, retiring: bool) -> Result<(), DeploymentError> {
    match target.stored.ownership()?.engine {
        ServiceEngine::Rustfs => service_account(target, next, retiring.then_some(former.id)).await?,
        ServiceEngine::Seaweedfs => {
            let container = &target.container();
            target.docker.replace_file(&target.project.namespace, container, administrator_upload(next, (!retiring).then_some(former))).await?;
            let options = bollard::query_parameters::KillContainerOptions { signal: "SIGHUP".to_owned() };
            target.docker.api().kill_container(container, Some(options)).await.map_err(DockerError::from)?;
        }
        engine => return Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") }),
    }
    let opens = async |key| {
        connect_as(target, key, async |server| match server.storage().bucket_names().await {
            Ok(_) => Ok(true),
            Err(source) if matches!(source.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Ok(false),
            Err(source) => Err(source.into()),
        })
        .await
    };
    let reloading = async {
        while !opens(next).await? || retiring && opens(former).await? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    };
    tokio::time::timeout(Ready::within().into(), reloading).await.map_err(std::io::Error::from)?
}

// --- [BUCKETS]

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.storage().bucket_names().await?.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> {
    connected(target, async |server| {
        server.storage().empty(name).await?;
        Ok(server.storage().delete_bucket(name).await?)
    })
    .await
}

pub(crate) async fn rotate(target: ServiceTarget<'_>, tenancy: Tenancy<'_>, key: AccessKey<'_>, former: Option<&str>, dormant: bool) -> Result<(), DeploymentError> {
    connected(target, async |server| {
        let rotated = server.rotate(tenancy, key, former).await?;
        (rotated || dormant).ok_or_else(|| Provider::S3Compatible.refuse(tenancy.user, Refusal::Absent).into())
    })
    .await
}

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>], retires: bool) -> Result<Vec<DeploymentError>, DeploymentError> {
    let ownership = target.stored.ownership()?;
    if ownership.engine == ServiceEngine::Rustfs {
        service_account(target, access_key(|word| target.stored.secret(word))?, None).await?;
    }
    let wanted = requests.iter().filter(|request| request.is_selected).filter_map(|request| {
        let ShareKind::Bucket(policy) = &request.share.kind else { return None };
        Some((request.share.native_name.as_str(), (request.share, bucket_spec(policy))))
    });
    let wanted = wanted.collect::<BTreeMap<_, _>>();
    connected(target, async |server| {
        let mut users = target.shares(requests);
        if retires {
            let declared = requests.iter().map(|request| &request.share.native_name).collect::<BTreeSet<_>>();
            users.extend(ownership.shares.keys().filter(|name| !declared.contains(name)).map(String::as_str));
        }
        let tenancies = users
            .into_iter()
            .filter(|user| !target.stored.instance.credentials.revoked.contains(*user))
            .map(|user| wanted.get(user).map_or_else(|| user.into(), |(share, _)| Tenancy { user, bucket: share.object() }));
        let planned = server.observe(tenancies, target.bound).await?.into_iter().map(|(tenancy, observed)| {
            let mut held = observed?;
            let grant = match wanted.get(tenancy.user) {
                Some((share, _)) if held.bucket.is_none() && share.origin.id().is_some() => return Err(Provider::S3Compatible.refuse(tenancy.bucket, Refusal::Absent).into()),
                Some((share, spec)) => Some(Grant {
                    key: access_key(|word| target.stored.credential(tenancy.user, word))?,
                    former: target.stored.instance.credentials.overlapping_keys.get(tenancy.user).map(ExposeSecret::expose_secret),
                    spec,
                    manage_bucket: !share.is_read(),
                }),
                None => {
                    held.bucket = held.bucket.filter(|_| ownership.shares.contains_key(tenancy.user));
                    None
                }
            };
            Ok::<_, DeploymentError>((tenancy, held.plan(tenancy, grant)?))
        });
        let (changes, refused): (BTreeMap<_, _>, Vec<_>) = planned.partition_result();
        let failed = server.apply(&changes, target.bound).await.into_iter().map(|(tenancy, (_, error))| DeploymentError::from(error).during(format!("change bucket {}", tenancy.bucket)));
        Ok(refused.into_iter().chain(failed).collect())
    })
    .await
}
