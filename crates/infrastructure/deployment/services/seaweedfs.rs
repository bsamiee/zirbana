use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Stop};
use zirbana_accounts::{Lookup, Provider, Refusal, Supplier};
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::seaweedfs::{Grant, Server, Tenancy};
use zirbana_placement::catalog::{Generated, REGION};
use zirbana_placement::services::{BucketPolicy, Share, ShareKind};

use super::containers::{ServiceContainer, volume};
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::DeploymentError;

// --- [VALUES] --------------------------------------------------------------------------

const PORT: NonZero<u16> = NonZero::new(8333).unwrap();

const READY: Ready<NonZero<u16>> = Ready::Probe { probe: Probe::Http(Http { port: PORT, path: HttpPath::from_static("/healthz") }), .. };

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Seaweedfs;

impl Service for Seaweedfs {
    fn containers(&self, ContainerRequest { secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
        let port = format!("-s3.port={PORT}");
        let command = [
            "mini",
            "-s3",
            "-ip=127.0.0.1",
            "-ip.bind=0.0.0.0",
            port.as_str(),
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
        NEVec::new(ServiceContainer {
            command: command.map(str::to_owned).into_nonempty_vec(),
            env: env.into_iter().filter_map(|(word, variable)| secrets.get(&word).map(|secret| (word, (variable, secret.clone())))).collect(),
            variables: &[("WEED_MASTER_VOLUME_GROWTH_COPY_1", "1")],
            port: PORT,
            storage: Some(volume("/data")),
            ready: READY,
            stop: Stop { .. },
            ..
        })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PORT, READY)]) }

    async fn reconcile(&self, target: ServiceTarget<'_>, shares: ServiceShares<'_>) -> Vec<DeploymentError> {
        let wanted = shares.requests.iter().filter_map(|request| {
            let ShareKind::Bucket(BucketPolicy { public, expire, lock }) = request.share.kind else { return None };
            let expiration_days = expire.map(|days| NonZero::<u32>::try_from(days.0).unwrap_or(NonZero::<u32>::MAX));
            Some((request.share, BucketSpec { public, expiration_days, append_only: lock, ..BucketSpec::default() }))
        });
        reconcile_buckets(target, &wanted.collect::<Vec<_>>()).await.unwrap_or_else(|failure| vec![failure])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let stored = target.stored;
    let administrator = AccessKey { id: stored.secret(Generated::AccessKeyId)?.expose_secret(), secret: stored.secret(Generated::SecretAccessKey)?.expose_secret(), session_token: None };
    let opened = |port| Server::connect(&format!("http://{}:{port}", Ipv4Addr::LOCALHOST), REGION, administrator, Ready::within().into());
    target.docker.with_loopback(stored.port(PORT)?, async |port| work(opened(port)).await).await
}

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.storage().bucket_names().await?.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())).await
}

pub(crate) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> {
    let deleting = connected(target, async |server| {
        let storage: &dyn Supplier<Bucket> = server.storage();
        match storage.find(Lookup::Id(name)).await? {
            Some(found) => Ok(storage.delete(&found, Uuid::nil()).await.map(drop)?),
            None => Ok(()),
        }
    });
    deleting.await
}

async fn reconcile_buckets(target: ServiceTarget<'_>, wanted: &[(&Share, BucketSpec)]) -> Result<Vec<DeploymentError>, DeploymentError> {
    let stored = target.stored;
    let reconciling = connected(target, async |server| {
        let logins = target.shares(wanted.iter().map(|(share, _)| share.native_name.as_str()));
        let tenancies = logins.into_iter().map(|user| wanted.iter().find(|(share, _)| share.native_name == user).map_or_else(|| user.into(), |(share, _)| Tenancy { user, bucket: share.object() }));
        let observed = server.observe(tenancies, target.bound).await;
        let planned = observed.into_iter().map(|(tenancy, observed)| {
            let held = observed?;
            let stated = wanted.iter().find(|(share, _)| share.native_name == tenancy.user);
            let is_missing = held.bucket.is_none() && stated.is_some_and(|(share, _)| share.origin.id().is_some());
            (!is_missing).ok_or_else(|| Provider::S3Compatible.refuse(tenancy.bucket, Refusal::Absent))?;
            let access = stated.map(|&(share, spec)| stored.credential(tenancy.user, Generated::AccessKeyId).map(|key| Grant { key: key.expose_secret(), spec, is_read: share.is_read() }));
            Ok(held.plan(tenancy, access.transpose()?)?)
        });
        let (changes, refused): (Vec<_>, Vec<DeploymentError>) = planned.partition_result();
        let changes = changes.into_iter().flatten().collect::<Vec<_>>();
        let keys = |user: &str| stored.credential(user, Generated::AccessKeyId).ok().zip(stored.credential(user, Generated::SecretAccessKey).ok());
        let failed = server.apply(&changes, keys, target.bound).await.into_values().filter_map(|outcome| outcome.failed).map(|(_, error)| DeploymentError::from(error));
        Ok(refused.into_iter().chain(failed).collect())
    });
    reconciling.await
}
