use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NonEmptyArrayExt, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready};
use zirbana::quantities::Size;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Provider, Refusal};
use zirbana_object_storage::tenants::{Engine, Grant, Server, Tenancy};
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine, ports};
use zirbana_placement::services::ShareKind;
use zirbana_service_manager::supervision::Stop;

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest, bucket_spec};
use crate::{DeploymentError, RecordError};

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn software(engine: ServiceEngine) -> Option<Engine> {
    match engine {
        ServiceEngine::Seaweedfs => Some(Engine::Seaweedfs),
        ServiceEngine::Rustfs => Some(Engine::Rustfs),
        ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => None,
    }
}

pub(super) fn ready(engine: ServiceEngine) -> Option<(NonZero<u16>, Ready<NonZero<u16>>)> {
    let (software, &port) = software(engine).zip(ports(engine).first())?;
    Some((port, Ready::Probe { probe: Probe::Exec(software.healthcheck(port)), .. }))
}

pub(super) fn container(engine: ServiceEngine, memory: Option<Size>, secrets: &BTreeMap<Generated, SecretString>) -> Option<ServiceContainer> {
    let (software, (port, ready)) = software(engine).zip(ready(engine))?;
    let (command, variables, settings) = match software {
        Engine::Seaweedfs => (
            [
                "mini",
                "-ip=127.0.0.1",
                &format!("-s3.port={port}"),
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
            ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "WEED_S3_SSE_KEY"],
            Vec::from_iter(memory.map(|Size(bytes)| ("GOMEMLIMIT", bytes.to_string()))),
        ),
        Engine::Rustfs => (nev!["rustfs".to_owned()], ["RUSTFS_ACCESS_KEY", "RUSTFS_SECRET_KEY", "RUSTFS_SSE_S3_MASTER_KEY"], vec![
            ("RUSTFS_ADDRESS", format!(":{port}")),
            ("RUSTFS_CONSOLE_ENABLE", "false".to_owned()),
            ("RUSTFS_CHECK_UPDATE", "false".to_owned()),
            ("RUSTFS_OBS_LOG_DIRECTORY", String::new()),
            ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", (Stop::GRACE.as_secs() / 2).to_string()),
        ]),
    };
    let secured = iter::zip(variables, [Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey]).map(|(variable, word)| (variable, secrets[&word].clone()));
    let env = secured.chain(settings.into_iter().map(|(variable, value)| (variable, value.into()))).collect();
    Some(ServiceContainer { command, env, volume: Some("/data"), port, ready, .. })
}

fn access_key<'stored>(read: impl Fn(Generated) -> Result<&'stored SecretString, RecordError>) -> Result<AccessKey<'stored>, RecordError> {
    Ok(AccessKey { id: read(Generated::AccessKeyId)?.expose_secret(), secret: read(Generated::SecretAccessKey)?.expose_secret(), session_token: None })
}

async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let (engine, administrator) = (target.stored.ownership()?.engine, access_key(|word| target.stored.secret(word))?);
    let unsupported = || DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") };
    let (software, &port) = software(engine).zip(ports(engine).first()).ok_or_else(unsupported)?;
    let connecting = async |published| work(Server::connect(software, &format!("http://{}:{published}", Ipv4Addr::LOCALHOST), REGION, administrator, Ready::within().into())).await;
    target.docker.with_loopback(target.stored.port(port)?, connecting).await
}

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

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let wanted = requests.iter().filter_map(|request| {
        let ShareKind::Bucket(policy) = &request.share.kind else { return None };
        Some((request.share.native_name.as_str(), (request.share, bucket_spec(policy))))
    });
    let wanted = wanted.collect::<BTreeMap<_, _>>();
    connected(target, async |server| {
        let tenancies = target.shares(requests).into_iter().map(|user| wanted.get(user).map_or_else(|| user.into(), |(share, _)| Tenancy { user, bucket: share.object() }));
        let planned = server.observe(tenancies, target.bound).await?.into_iter().map(|(tenancy, observed)| {
            let held = observed?;
            let grant = match wanted.get(tenancy.user) {
                Some((share, _)) if held.bucket.is_none() && share.origin.id().is_some() => return Err(Provider::S3Compatible.refuse(tenancy.bucket, Refusal::Absent).into()),
                Some((share, spec)) => Some(Grant { key: access_key(|word| target.stored.credential(tenancy.user, word))?, spec, is_read: share.is_read(), .. }),
                None => None,
            };
            Ok::<_, DeploymentError>((tenancy, held.plan(tenancy, grant)?))
        });
        let (changes, refused): (BTreeMap<_, _>, Vec<_>) = planned.partition_result();
        let failed = server.apply(&changes, target.bound).await.into_iter().map(|(tenancy, (_, error))| DeploymentError::from(error).during(format!("change bucket {}", tenancy.bucket)));
        Ok(refused.into_iter().chain(failed).collect())
    })
    .await
}
