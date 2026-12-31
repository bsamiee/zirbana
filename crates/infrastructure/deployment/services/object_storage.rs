use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Probed, Ready};
use zirbana::grant;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Difference, ProviderError, Refusal, aws_sdk::AccessKey};
use zirbana_docker::ContainerSpec;
use zirbana_object_storage::PORT;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::container::{Container, DiskSpace, ServerConfig};
use zirbana_object_storage::servers::{Access, BucketPlan, Desired, Engine, Failures, Grant, Management, Plan, Server, UserPlan};
use zirbana_placement::services::{BucketPolicy, Instance, Share};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::exchange::Task;

use super::traefik::{Front, Overwrites};
use super::{ServiceTarget, Settled, ShareRequest, bucket_spec};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::errors::class::FailureClass;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential};
use crate::state::record::{self, InstanceRecord, MemberRecord, Record};
use crate::state::work::databases;

// --- [VALUES] --------------------------------------------------------------------------

const CHANGES_WITHIN: Duration = Duration::from_secs(90);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Probed<Ready>) { (PORT, Probe::Exec(engine.healthcheck(PORT)).into()) }

pub(super) fn container(target: ServiceTarget<'_>, engine: Engine, image: PinnedImage, memory: Option<Size>, volume: Option<String>) -> Result<ContainerSpec, DeploymentError> {
    let ServiceTarget { docker, stored } = target;
    let config = ServerConfig {
        engine,
        encryption_key: stored.encryption_key()?,
        memory_target: memory.map(|Size(bytes)| bytes),
        volume,
        stop_timeout: Stop::GRACE,
        settings: stored.instance.startup.iter().map(|(name, value)| (name.clone(), value.to_string())).collect(),
        ..
    };
    Ok(config.container(&docker.project, stored.name.as_ref(), image, None)?)
}

// --- [ENTRANCES]

pub(super) fn front(stored: MemberRecord<'_>, overwrites: Overwrites) -> Result<Front<'_>, DeploymentError> {
    Ok(Front { name: stored.name, listen: stored.port(PORT)?, upstream: PORT, overwrites, .. })
}

impl Record {
    pub(crate) fn fronts(&self, machine: Option<&Name>, overwrites: Overwrites, includes: impl Fn(&Name) -> bool) -> Vec<Front<'_>> {
        self.proxied().filter(|name| includes(name)).filter_map(|name| front(self.member(name, machine).ok()?, overwrites).ok()).collect()
    }
}

// --- [ADMINISTRATION]

fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::ObjectStorage(engine) => Ok(Container { docker: target.docker, name: container, engine: *engine, proxy: Some(target.stored.port(PORT)?) }),
        engine => Err(DeploymentError::refused(target.stored.name, format!("{engine} keeps no buckets"))),
    }
}

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let name = target.container();
    let container = server(target, &name)?;
    match container.with_server(CHANGES_WITHIN, work).await {
        Err(failure) => Err(with_disk(container, failure).await),
        done => done,
    }
}

async fn with_disk(container: Container<'_>, failure: DeploymentError) -> DeploymentError {
    match failure.class() {
        FailureClass::Unavailable => match container.disk_space().await {
            Ok(disk) => failure.during(format!("use container {}, which has {disk}", container.name)),
            Err(_) => failure,
        },
        FailureClass::Paused | FailureClass::Retry | FailureClass::Refused | FailureClass::Forbidden | FailureClass::Defect => failure,
    }
}

pub(crate) async fn disk_space(target: ServiceTarget<'_>) -> Result<DiskSpace, DeploymentError> { Ok(server(target, &target.container())?.disk_space().await?) }

// --- [BUCKETS]

pub(crate) async fn rotate(target: ServiceTarget<'_>, (user, bucket): (&str, &str), key: AccessKey<'_>, former: Option<&str>, dormant: bool) -> Result<(), DeploymentError> {
    connected(target, async |server| match server.rotate(user, bucket, key, former).await {
        Err(error) if dormant && error.refusal() == Some(Refusal::Absent) => Ok(()),
        rotated => Ok(rotated?),
    })
    .await
}

fn management(share: &Share, policy: &BucketPolicy) -> Option<Management> {
    match &share.origin {
        Origin::Create => Some(Management::Create(BucketSpec { unfinished_upload_days: Some(BucketSpec::UNFINISHED_UPLOAD_DAYS), ..bucket_spec(policy) })),
        Origin::Adopt { .. } => Some(Management::Adopt(bucket_spec(policy))),
        Origin::Existing(_) => None,
    }
}

fn desired<'share>(stored: InstanceRecord<'share>, shares: &[(&'share Share, &'share BucketPolicy)]) -> (Desired<'share>, Vec<(String, DeploymentError)>) {
    let managed = shares.iter().filter_map(|&(share, policy)| Some((share.object(), management(share, policy)?)));
    let granted = shares.iter().map(|&(share, policy)| {
        let user = share.native_name.as_str();
        let access = if share.is_read() && policy.lock { Access::Append } else { Access::Write };
        let key = stored.instance.key(user).ok_or_else(|| (user.to_owned(), stored.missing(format_args!("access key of `{user}`"))))?;
        let former = stored.instance.logins.get(user).and_then(|login| Some(login.overlapping()?.try_as_key_ref()?.id.expose_secret()));
        Ok::<_, (String, DeploymentError)>((user, Some(Grant { bucket: share.object(), access, key: key.access(), former })))
    });
    let (users, missing) = granted.partition_result();
    (Desired { buckets: managed.collect(), users }, missing)
}

pub(super) async fn settle(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>], state: &Snapshot, leaving: BTreeSet<&str>, tasks: &[Task<Backends>]) -> Result<Settled, DeploymentError> {
    let (stored, ownership) = (target.stored.instance, target.stored.ownership()?);
    let is_open = |user: &str| !stored.is_revoked(user);
    let selected = requests.iter().filter(|request| request.is_selected && is_open(&request.share.native_name));
    let shares = selected.filter_map(|request| Some((request.share, request.share.kind.try_as_bucket_ref()?))).collect::<Vec<_>>();
    let (Desired { buckets, users }, unrecorded) = desired(*target.stored, &shares);
    let leaving = leaving.into_iter().filter(|user| is_open(user)).collect::<Vec<_>>();
    let relinquished = leaving.iter().filter(|user| ownership.shares.contains_key(**user)).map(|user| (*user, Management::Relinquish));
    let lent = target.lent(state, tasks).filter_map(|(object, credential, access)| {
        let (Content::Bucket(bucket), Credential::Bucket { user, key }) = (&object.content, credential) else { return None };
        let access = match access {
            Some(grant::Access::Read) => Access::Read,
            Some(grant::Access::Write) => Access::Write,
            None => Access::Revoked,
        };
        Some((user.as_str(), Some(Grant { bucket, access, key: key.access(), .. })))
    });
    let desired = Desired { buckets: relinquished.chain(buckets).collect(), users: leaving.iter().map(|user| (*user, None)).chain(users).chain(lent).collect() };
    let used = desired.users.iter().map(|(user, grant)| (*user, grant.filter(|grant| grant.access != Access::Revoked).map_or(*user, |grant| grant.bucket))).collect::<BTreeMap<_, _>>();

    let (locked, Failures { buckets, mut users }) = connected(target, async |server| {
        let plan = server.plan(&desired).await?;
        let locked = plan.locked().map(str::to_owned).collect();
        Ok((locked, server.apply(plan).await))
    })
    .await?;
    let buckets = buckets.into_iter().map(|(name, error)| (name, DeploymentError::from(error).during(format!("change bucket {name}")))).collect::<BTreeMap<_, _>>();
    let refused = used.iter().filter_map(|(user, bucket)| {
        let unchanged = buckets.get(bucket).filter(|_| user == bucket || !used.contains_key(bucket)).cloned();
        let denied = users.remove(user).filter(|error| unchanged.is_none() || error.refusal() != Some(Refusal::Absent));
        let denied = denied.map(|error| DeploymentError::from(error).during(format!("change the access of `{user}`")));
        Some(((*user).to_owned(), DeploymentError::all(unchanged.into_iter().chain(denied)).err()?))
    });
    let (unit, refused) = (target.container(), unrecorded.into_iter().chain(refused).collect::<Vec<_>>());
    let container = server(target, &unit)?;
    let explaining = stream::iter(refused).map(async |(user, failure)| (user, with_disk(container, failure).await));
    Ok(Settled { locked, refused: explaining.buffered(target.docker.concurrency.get()).collect().await, .. })
}

// --- [REVIEW]

pub(crate) async fn review<P>(
    target: ServiceTarget<'_>,
    instance: &Instance<P>,
    state: &Snapshot,
    includes: impl Fn(&Address) -> bool,
) -> Result<Vec<(Address, Result<ResourceObservation, DeploymentError>)>, DeploymentError> {
    let stored = *target.stored;
    let selected = instance.shares.iter().filter(|share| includes(&share.owner) && !stored.instance.is_revoked(&share.native_name));
    let shares = selected.filter_map(|share| Some((share, share.kind.try_as_bucket_ref()?))).collect::<Vec<_>>();
    let (desired, _) = desired(stored, &shares);
    let Plan { mut buckets, mut users } = connected(target, async |server| Ok(server.plan(&desired).await?)).await?;
    let reviewed = shares.iter().filter_map(|(share, _)| {
        let bucket = (!share.is_read()).then(|| buckets.remove(share.object())).flatten();
        let user = users.remove(share.native_name.as_str());
        (bucket.is_some() || user.is_some()).then(|| (share.owner.clone(), observation(share, state, bucket, user)))
    });
    Ok(reviewed.collect())
}

fn observation(share: &Share, state: &Snapshot, bucket: Option<BucketPlan>, user: Option<Result<UserPlan<'_>, ProviderError>>) -> Result<ResourceObservation, DeploymentError> {
    let deletes_objects = bucket.as_ref().is_some_and(BucketPlan::deletes_objects);
    let (bucket, changes) = bucket.map(|plan| (plan.observed, plan.changes)).unzip();
    let changes = changes.transpose()?.unwrap_or_default();
    let access = user.transpose()?.map_or_default(|plan| plan.differences);
    let changed = iter::chain(changes.iter().map(|change| &change.difference), &access).map(|difference| difference.field.to_string()).collect::<BTreeSet<_>>();
    let settings = bucket.iter().flatten().flat_map(|bucket| fields(share, state, bucket));
    let unfinished = changes.iter().map(|change| &change.difference).filter(|difference| difference.field == "unfinishedUploadDays" && matches!(bucket, Some(Some(_)))).cloned();
    let undeclared = unfinished
        .chain(access)
        .filter_map(|Difference { field, desired, observed }| Field::compared(field, [Reading::Unknown, desired.into(), Some(observed).filter(|value| !value.is_null()).into()]))
        .map(|field| field.about(share.object()));
    Ok(ResourceObservation {
        state: match &bucket {
            Some(None) => ObservedState::Absent,
            Some(Some(_)) | None => changed.into(),
        },
        effects: deletes_objects.then_some((Interruption::None, DataEffect::Deleted)),
        fields: settings.chain(undeclared).collect(),
        ..
    })
}

pub(crate) fn fields(share: &Share, state: &Snapshot, bucket: &Bucket) -> impl Iterator<Item = Field> {
    let declared = share.policy();
    let recorded = state.work_of::<databases::Share>(&share.owner).and_then(|share| share.kind.try_as_bucket_ref());
    let settings = bucket.settings();
    let expiration = |policy: &BucketPolicy| policy.expire.map(|days| NonZero::<u32>::from(days.0)).into_iter().collect::<BTreeSet<_>>();
    let compared = [
        Field::of("public", declared.map(|policy| policy.public), recorded.map(|policy| policy.public), settings.public),
        Field::of("origins", declared.map(|policy| &policy.origins), recorded.map(|policy| &policy.origins), settings.origins),
        Field::of("lock", declared.map(|policy| policy.lock), recorded.map(|policy| policy.lock), settings.object_lock.map(|lock| lock.mode.is_some())),
        Field::of("expirationDays", declared.map(expiration), recorded.map(expiration), settings.expiration_days),
    ];
    compared.into_iter().flatten().map(move |field| field.about(share.object()))
}
