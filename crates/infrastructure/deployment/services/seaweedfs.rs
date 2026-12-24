use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::ExposeSecret;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Stop};
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::seaweedfs::{BucketSpec, RuleNames, Server};
use zirbana_placement::catalog::{Generated, REGION};
use zirbana_placement::services::{BucketPolicy, ShareKind};

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget, raised};
use crate::{DeploymentError, DriverError};

// --- [VALUES] --------------------------------------------------------------------------

const PORT: NonZero<u16> = NonZero::new(8333).unwrap();

const READY: Ready<NonZero<u16>> = Ready::Probe { probe: Probe::Http(Http { port: PORT, path: HttpPath::from_static("/healthz") }), .. };

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Seaweedfs;

impl Service for Seaweedfs {
    fn containers(&self, ContainerRequest { mode, secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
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
            storage: mode.storage("/data", None),
            ready: READY,
            stop: Stop { .. },
            ..
        })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PORT, READY)]) }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        _: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError> {
        let wanted = shares.requests.iter().filter_map(|request| {
            let ShareKind::Bucket(BucketPolicy { public, expire, lock }) = request.share.kind else { return None };
            let expiration_days = expire.map(|days| NonZero::<u32>::try_from(days.0).unwrap_or(NonZero::<u32>::MAX));
            Some((request.share.native_name.as_str(), BucketSpec { public, expiration_days, append_only: lock }))
        });
        Ok((BTreeSet::new(), reconcile_buckets(target, &wanted.collect()).await.unwrap_or_else(|failure| vec![failure])))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn reconcile_buckets(target: ServiceTarget<'_>, wanted: &BTreeMap<&str, BucketSpec>) -> Result<Vec<DriverError>, DriverError> {
    const RULES: RuleNames<'static> = RuleNames { public_statement: "ZirbanaPublicRead", expiration_rule: "zirbana-expire" };
    let stored = target.stored;
    let administrator = AccessKey { id: stored.secret(Generated::AccessKeyId)?.expose_secret(), secret: stored.secret(Generated::SecretAccessKey)?.expose_secret(), session_token: None };
    let server = Server::connect(&format!("http://{}:{}", Ipv4Addr::LOCALHOST, stored.port(PORT)?), REGION, administrator, Ready::within().into());
    let observed = server.observe(target.shares(wanted.keys().copied()), target.bound).await;
    let planned = observed.into_iter().map(|(bucket, observed)| {
        let key = wanted.get(bucket).map(|&spec| stored.credential(bucket, Generated::AccessKeyId).map(|key| (key.expose_secret(), spec))).transpose().map_err(DriverError::from)?;
        observed.map_err(raised)?.plan(bucket, key, RULES).map_err(raised)
    });
    let (changes, refused): (Vec<_>, Vec<NEVec<DriverError>>) = planned.partition_result();
    let changes = changes.into_iter().flatten().collect::<Vec<_>>();
    let keys = |user: &str| stored.credential(user, Generated::AccessKeyId).ok().zip(stored.credential(user, Generated::SecretAccessKey).ok());
    let failed = server.apply(&changes, keys, target.bound).await.into_values().filter_map(|outcome| outcome.failed).map(|(_, error)| DriverError::from(error));
    Ok(refused.into_iter().flatten().chain(failed).collect())
}
