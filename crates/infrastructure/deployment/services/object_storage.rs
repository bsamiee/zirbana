use core::{iter, num::NonZero};
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use itertools::Itertools;
use secrecy::ExposeSecret;
use zirbana::grant;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Difference, ProviderError, Refusal, aws_sdk::AccessKey};
use zirbana_docker::ContainerSpec;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::container::{Container, DiskSpace, ServerConfig};
use zirbana_object_storage::servers::{Access, BucketPlan, Desired, Failures, Grant, Management, Plan, Server, UserPlan};
use zirbana_object_storage::{Engine, PORT};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{BucketPolicy, Instance, Share};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::exchange::Task;

use super::{ServiceTarget, Settled, ShareRequest, bucket_spec};
use crate::DeploymentError;
use crate::changes::observation::{Field, Reading, ResourceObservation};
use crate::errors::class::FailureClass;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential};
use crate::state::record::InstanceRecord;
use crate::state::work::databases;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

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

// --- [ADMINISTRATION]

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let name = target.container();
    let container = server(target, &name)?;
    match container.with_server(Server::LIMIT, work).await {
        Err(failure) => Err(with_disk(container, failure).await),
        done => done,
    }
}

pub(crate) async fn disk_space(target: ServiceTarget<'_>) -> Result<DiskSpace, DeploymentError> { Ok(server(target, &target.container())?.disk_space().await?) }

fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match target.stored.ownership()?.engine {
        ServiceEngine::ObjectStorage(engine) => Ok(Container { docker: target.docker, name: container, engine, proxy: Some(target.stored.port(PORT)?) }),
        engine => Err(DeploymentError::refused(target.stored.name, format!("{engine} keeps no buckets"))),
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

// --- [BUCKETS]

pub(crate) async fn rotate(target: ServiceTarget<'_>, (user, bucket): (&str, &str), key: AccessKey<'_>, former: Option<&str>, dormant: bool) -> Result<(), DeploymentError> {
    connected(target, async |server| match server.rotate(user, bucket, key, former).await {
        Err(error) if dormant && error.refusal() == Some(Refusal::Absent) => Ok(()),
        rotated => Ok(rotated?),
    })
    .await
}

pub(super) async fn settle(target: ServiceTarget<'_>, requests: &[ShareRequest<'_>], state: &Snapshot, leaving: BTreeSet<&str>, tasks: &[Task<Backends>]) -> Result<Settled, DeploymentError> {
    let ownership = target.stored.ownership()?;
    let (Desired { buckets, users }, unrecorded) = desired(*target.stored, requests.iter().filter(|request| request.is_selected).map(|request| request.share));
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

    let (locked, Failures { buckets, mut users }) = connected(target, async |server| {
        let plan = server.plan(&desired).await?;
        let locked = plan.locked_buckets().map(str::to_owned).collect();
        Ok((locked, server.apply(plan).await))
    })
    .await?;
    users.retain(|user, error| !buckets.contains_key(user) || error.refusal() != Some(Refusal::Absent));
    let users = users.into_iter().map(|(user, error)| (user.to_owned(), DeploymentError::from(error).during(format!("change the access of `{user}`"))));
    let buckets = buckets.into_iter().map(|(name, error)| (name.to_owned(), DeploymentError::from(error).during(format!("change bucket {name}"))));
    let refused = unrecorded.into_iter().chain(users).chain(buckets).into_grouping_map().reduce(|first: DeploymentError, _, other| first.beside(other));
    let unit = target.container();
    let container = server(target, &unit)?;
    let explaining = stream::iter(refused).map(async |(user, failure)| (user, with_disk(container, failure).await));
    Ok(Settled { locked, refused: explaining.buffered(target.docker.concurrency.get()).collect().await, .. })
}

fn desired<'share>(stored: InstanceRecord<'share>, shares: impl Iterator<Item = &'share Share>) -> (Desired<'share>, Vec<(String, DeploymentError)>) {
    let shares = shares.filter(|share| !stored.instance.is_revoked(&share.native_name)).filter_map(|share| Some((share, share.kind.try_as_bucket_ref()?))).collect::<Vec<_>>();
    let managed = shares.iter().filter_map(|&(share, policy)| match &share.origin {
        Origin::Create => Some((share.object(), Management::Create(BucketSpec { unfinished_upload_days: Some(BucketSpec::UNFINISHED_UPLOAD_DAYS), ..bucket_spec(policy) }))),
        Origin::Adopt { .. } => Some((share.object(), Management::Adopt(bucket_spec(policy)))),
        Origin::Existing(_) => None,
    });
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

// --- [REVIEW]

pub(crate) async fn review<P>(
    target: ServiceTarget<'_>,
    instance: &Instance<P>,
    state: &Snapshot,
    includes: impl Fn(&Address) -> bool,
) -> Result<Vec<(Address, Result<ResourceObservation, DeploymentError>)>, DeploymentError> {
    let shares = || instance.shares.iter().filter(|share| includes(&share.owner));
    let (desired, _) = desired(*target.stored, shares());
    let Plan { mut buckets, mut users } = connected(target, async |server| Ok(server.plan(&desired).await?)).await?;
    let reviewed = shares().filter_map(|share| {
        let (bucket, user) = (buckets.remove(share.native_name.as_str()), users.remove(share.native_name.as_str()));
        (bucket.is_some() || user.is_some()).then(|| (share.owner.clone(), observation(share, state, bucket, user)))
    });
    Ok(reviewed.collect())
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

fn observation(share: &Share, state: &Snapshot, bucket: Option<Result<BucketPlan, ProviderError>>, user: Option<Result<UserPlan<'_>, ProviderError>>) -> Result<ResourceObservation, DeploymentError> {
    let bucket = bucket.transpose()?;
    let deletes_objects = bucket.as_ref().is_some_and(BucketPlan::deletes_objects);
    let (bucket, changes) = bucket.map(|BucketPlan { observed, changes }| (observed, changes)).unzip();
    let changes = changes.unwrap_or_default();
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
