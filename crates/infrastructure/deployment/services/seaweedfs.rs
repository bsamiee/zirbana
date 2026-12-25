use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NonEmptyArrayExt;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::app::process::{Probe, Ready};
use zirbana::quantities::Size;
use zirbana_accounts::{Lookup, Provider, Refusal, Supplier};
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::seaweedfs::{Grant, Server, Tenancy, healthcheck};
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine, ports};
use zirbana_placement::services::{BucketPolicy, ShareKind};

use super::containers::ServiceContainer;
use super::{ServiceTarget, ShareRequest};
use crate::DeploymentError;

// --- [VALUES] --------------------------------------------------------------------------

const PORT: NonZero<u16> = *ports(ServiceEngine::Seaweedfs).first().unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready() -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready::Probe { probe: Probe::Exec(healthcheck(PORT)), .. }) }

pub(super) fn container(memory: Option<Size>, secrets: &BTreeMap<Generated, SecretString>) -> ServiceContainer {
    let listen = format!("-s3.port={PORT}");
    let command = [
        "mini",
        "-s3",
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        listen.as_str(),
        "-master.volumeSizeLimitMB=1024",
        "-master.telemetry=false",
        "-webdav=false",
        "-admin.ui=false",
        "-admin.port.legacy=0",
        "-s3.port.iceberg=0",
        "-s3.port.lance=0",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
        "-metricsPort=9327",
    ];
    let env = [(Generated::AccessKeyId, "AWS_ACCESS_KEY_ID"), (Generated::SecretAccessKey, "AWS_SECRET_ACCESS_KEY"), (Generated::KeyEncryptionKey, "WEED_S3_SSE_KEK")];
    let env = env.into_iter().filter_map(|(word, variable)| Some((variable, secrets.get(&word)?.clone()))).chain([("WEED_MASTER_VOLUME_GROWTH_COPY_1", "1".into())]);
    let env = env.chain(memory.map(|Size(bytes)| ("GOMEMLIMIT", bytes.to_string().into())));
    let (port, ready) = ready();
    ServiceContainer { command: command.map(str::to_owned).into_nonempty_vec(), env: env.collect(), volume: Some("/data"), port, ready, .. }
}

async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let stored = target.stored;
    let administrator = AccessKey { id: stored.secret(Generated::AccessKeyId)?.expose_secret(), secret: stored.secret(Generated::SecretAccessKey)?.expose_secret(), session_token: None };
    let opened = |port| Server::connect(&format!("http://{}:{port}", Ipv4Addr::LOCALHOST), REGION, administrator, Ready::within().into());
    target.docker.with_loopback(stored.port(PORT)?, async |port| work(opened(port)).await).await
}

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.storage().bucket_names().await?.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> {
    let deleting = connected(target, async |server| {
        let storage: &dyn Supplier<Bucket> = server.storage();
        match storage.find(Lookup::Id(name)).await? {
            Some(found) => {
                server.storage().empty(name).await?;
                Ok(storage.delete(&found, Uuid::nil()).await.map(drop)?)
            }
            None => Ok(()),
        }
    });
    deleting.await
}

pub(super) async fn reconcile(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let stored = target.stored;
    let wanted = requests.iter().filter_map(|request| {
        let ShareKind::Bucket(BucketPolicy { public, expire, lock }) = request.share.kind else { return None };
        let expiration_days = expire.map(|days| NonZero::<u32>::try_from(days.0).unwrap_or(NonZero::<u32>::MAX));
        Some((request.share.native_name.as_str(), (request.share, BucketSpec { public, expiration_days, append_only: lock, ..BucketSpec::default() })))
    });
    let wanted = wanted.collect::<BTreeMap<_, _>>();
    connected(target, async |server| {
        let logins = target.shares(requests);
        let tenancies = logins.into_iter().map(|user| wanted.get(user).map_or_else(|| user.into(), |(share, _)| Tenancy { user, bucket: share.object() }));
        let planned = server.observe(tenancies, target.bound).await?.into_iter().map(|(tenancy, observed)| {
            let (held, stated) = (observed?, wanted.get(tenancy.user));
            let is_missing = held.bucket.is_none() && stated.is_some_and(|(share, _)| share.origin.id().is_some());
            (!is_missing).ok_or_else(|| Provider::S3Compatible.refuse(tenancy.bucket, Refusal::Absent))?;
            let access = stated.map(|&(share, spec)| {
                let read = |word| stored.credential(tenancy.user, word).map(SecretString::expose_secret);
                let key = AccessKey { id: read(Generated::AccessKeyId)?, secret: read(Generated::SecretAccessKey)?, session_token: None };
                Ok::<_, DeploymentError>(Grant { key, spec, is_read: share.is_read(), .. })
            });
            Ok((tenancy, held.plan(tenancy, access.transpose()?)?))
        });
        let (changes, refused): (BTreeMap<_, _>, Vec<DeploymentError>) = planned.partition_result();
        let failed = server.apply(&changes, target.bound).await.into_iter().map(|(tenancy, (_, error))| DeploymentError::from(error).during(format!("change bucket {}", tenancy.bucket)));
        Ok(refused.into_iter().chain(failed).collect())
    })
    .await
}
