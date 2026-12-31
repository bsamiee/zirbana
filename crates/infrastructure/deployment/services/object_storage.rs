use core::{convert::identity, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools, chain};
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::grouped;
use zirbana::grant::{self, Terms};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Difference, ProviderError, Refusal, aws_sdk::AccessKey};
use zirbana_docker::ContainerSpec;
use zirbana_object_storage::PORT;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};
use zirbana_object_storage::container::{Container, DiskSpace, ServerConfig, Storage};
use zirbana_object_storage::servers::{Access, BucketPlan, Desired, Engine, Failures, Grant, Management, Plan, Server, UserPlan};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::exchange::{Effect, Task};

use super::containers::ServiceLifetime;
use super::traefik::{Front, Overwrites};
use super::{ServiceTarget, Settled, ShareRequest, bucket_spec};
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::errors::class::FailureClass;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, ServedObject};
use crate::state::record::{self, InstanceRecord, MemberRecord, Record};
use crate::state::work::databases;
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const CHANGES_WITHIN: Duration = Duration::from_secs(90);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.healthcheck(PORT)), .. }) }

pub(super) fn container(target: ServiceTarget<'_>, engine: Engine, image: PinnedImage, memory: Option<Size>, lifetime: ServiceLifetime<'_>) -> Result<ContainerSpec, DeploymentError> {
    let ServiceTarget { docker, stored } = target;
    let config = ServerConfig {
        engine,
        encryption_key: stored.secret(Generated::KeyEncryptionKey)?,
        memory_target: memory.map(|Size(bytes)| bytes),
        storage: lifetime.volume(target.container()).map_or(Storage::Disposable, |volume| Storage::Durable { volume: Some(volume) }),
        stop_timeout: Stop::GRACE,
        settings: stored.instance.startup.iter().map(|(name, value)| (name.clone(), value.to_string())).collect(),
        ..
    };
    Ok(config.container(&docker.project, stored.name.as_ref(), image, None)?)
}

// --- [ENTRANCES]

pub(super) fn front(stored: MemberRecord<'_>, overwrites: Overwrites) -> Result<Front<'_>, RecordError> { Ok(Front { name: stored.name, listen: stored.port(PORT)?, upstream: PORT, overwrites, .. }) }

impl Record {
    pub(crate) fn fronts(&self, machine: Option<&Name>, overwrites: Overwrites, includes: impl Fn(&Name) -> bool) -> Vec<Front<'_>> {
        self.proxied().filter(|name| includes(name)).filter_map(|name| front(self.member(name, machine).ok()?, overwrites).ok()).collect()
    }
}

// --- [ADMINISTRATION]

fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::ObjectStorage(engine) => Ok(Container { docker: target.docker, name: container, engine: *engine, proxy: Some(target.stored.port(PORT)?) }),
        engine => Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") }),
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

fn grant<'share>(stored: InstanceRecord<'share>, share: &'share Share, policy: &BucketPolicy) -> Result<Grant<'share>, RecordError> {
    let user = share.native_name.as_str();
    let access = if share.is_read() && policy.lock { Access::Append } else { Access::Write };
    let [id, secret] = [Generated::AccessKeyId, Generated::SecretAccessKey].try_map(|word| Ok::<_, RecordError>(stored.credential(user, word)?.expose_secret()))?;
    let former = stored.instance.credentials.overlapping_keys.get(user).map(ExposeSecret::expose_secret);
    Ok(Grant { bucket: share.object(), access, key: AccessKey { id, secret, session_token: None }, former })
}

pub(super) async fn reconcile<'request>(
    target: ServiceTarget<'request>,
    requests: &'request [ShareRequest<'_>],
    state: &'request Snapshot,
    leaving: BTreeSet<&'request str>,
) -> Result<Settled<'request>, DeploymentError> {
    let (stored, ownership) = (target.stored.instance, target.stored.ownership()?);
    let consumers = state.lent_logins(target.stored.name).filter_map(|(object, lease, login)| lent(object, &lease.terms, login.credential.as_ref()?)).collect::<BTreeMap<_, _>>();
    let is_open = |user: &str| !stored.credentials.revoked.contains(user);
    let selected = requests.iter().filter(|request| request.is_selected && is_open(&request.share.native_name));
    let shares = selected.filter_map(|request| if let ShareKind::Bucket(policy) = &request.share.kind { Some((request.share, policy)) } else { None }).collect::<Vec<_>>();
    let managed = shares.iter().filter_map(|(share, policy)| Some((share.object(), management(share, policy)?)));
    let (granted, unrecorded): (Vec<_>, Vec<_>) = shares.iter().partition_map(|(share, policy)| match grant(*target.stored, share, policy) {
        Ok(grant) => Either::Left((share.native_name.as_str(), Some(grant))),
        Err(missing) => Either::Right((share.native_name.as_str(), [DeploymentError::from(missing)])),
    });

    let leaving = leaving.into_iter().filter(|user| is_open(user)).collect::<Vec<_>>();
    let relinquished = leaving.iter().filter(|user| ownership.shares.contains_key(**user)).map(|user| (*user, Management::Relinquish));
    let users = leaving.iter().map(|user| (*user, None)).chain(granted).chain(consumers.into_iter().map(|(user, grant)| (user, Some(grant))));
    let desired = Desired { buckets: relinquished.chain(managed).collect(), users: users.collect() };

    let (locked, Failures { buckets, users }) = connected(target, async |server| {
        let plan = server.plan(&desired, target.docker.concurrency).await?;
        let locked = plan.locked().map(str::to_owned).collect();
        Ok((locked, server.apply(plan, target.docker.concurrency).await))
    })
    .await?;
    let using = shares.iter().map(|(share, _)| (share.native_name.as_str(), share.object())).chain(leaving.iter().map(|user| (*user, *user))).collect::<BTreeMap<_, _>>();
    let buckets = buckets.into_iter().map(|(name, error)| (name, Arc::new(DeploymentError::from(error).during(format!("change bucket {name}"))))).collect::<BTreeMap<_, _>>();
    let concerned = using.iter().filter(|(user, bucket)| user == bucket || !using.contains_key(*bucket));
    let unchanged = concerned.filter_map(|(user, bucket)| Some((*user, [DeploymentError::from(Arc::clone(buckets.get(bucket)?))]))).collect::<BTreeMap<_, _>>();
    let users = users.into_iter().filter(|(user, error)| using.contains_key(user) && (error.refusal() != Some(Refusal::Absent) || !unchanged.contains_key(user)));
    let users = users.map(|(user, error)| (user, [DeploymentError::from(error).during(format!("change the access of `{user}`"))])).collect::<Vec<_>>();
    let refused = grouped::<_, _, Vec<_>>(chain!(unrecorded, unchanged, users)).into_iter().filter_map(|(name, errors)| Some((name, DeploymentError::all(errors).err()?)));
    Ok(Settled { locked, refused: explained(target, refused).await? })
}

async fn explained<K: Ord>(target: ServiceTarget<'_>, refused: impl Iterator<Item = (K, DeploymentError)>) -> Result<BTreeMap<K, DeploymentError>, DeploymentError> {
    let unit = target.container();
    let container = server(target, &unit)?;
    Ok(stream::iter(refused).map(async |(name, failure)| (name, with_disk(container, failure).await)).buffered(target.docker.concurrency.get()).collect().await)
}

// --- [CONSUMERS]

fn lent<'lent>(object: &'lent ServedObject, terms: &Terms, credential: &'lent Credential) -> Option<(&'lent str, Grant<'lent>)> {
    let (Content::Bucket(bucket), Credential::Bucket { user, key }) = (&object.content, credential) else { return None };
    let access = match terms.access {
        grant::Access::Read => Access::Read,
        grant::Access::Write => Access::Write,
    };
    Some((user, Grant { bucket, access, key: key.access(), .. }))
}

pub(crate) async fn lend(target: ServiceTarget<'_>, tasks: &[Task<Backends>]) -> Result<BTreeMap<String, DeploymentError>, DeploymentError> {
    let logins = tasks.iter().map(|task| {
        let login = task.server.as_ref().zip(task.credential.as_ref()).and_then(|(object, credential)| lent(object, &task.terms, credential));
        let login = login.ok_or_else(|| target.stored.missing(format!("login of `{}` to `{}`", task.consumer, task.object)))?;
        Ok(match task.effect {
            Effect::End => Either::Left(login),
            Effect::Issue(_) => Either::Right(login),
        })
    });
    let (ending, issuing): (Vec<_>, BTreeMap<_, _>) = logins.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(identity);
    let desired = Desired { users: issuing.iter().map(|(user, grant)| (*user, Some(*grant))).collect(), ..Desired::default() };
    let (Failures { buckets, users }, unended) = connected(target, async |server| {
        let issued = server.apply(server.plan(&desired, target.docker.concurrency).await?, target.docker.concurrency).await;
        let revoking = stream::iter(ending).map(async |(user, Grant { key, .. })| Some((user, server.revoke(user, key).await.err()?)));
        Ok((issued, revoking.buffer_unordered(target.docker.concurrency.get()).collect::<Vec<_>>().await))
    })
    .await?;
    let unread = buckets.into_iter().map(|(bucket, errors)| (bucket, Arc::new(DeploymentError::from(errors)))).collect::<BTreeMap<_, _>>();
    let unissued = users.into_iter().map(|(user, error)| {
        let cause = issuing.get(user).and_then(|grant| unread.get(grant.bucket)).map(|cause| Arc::clone(cause).into());
        (user, iter::once(DeploymentError::from(error)).chain(cause).collect::<Vec<_>>())
    });
    let unended = unended.into_iter().flatten().map(|(user, error)| (user, vec![DeploymentError::from(error)]));
    explained(target, unissued.chain(unended).filter_map(|(user, errors)| Some((user.to_owned(), DeploymentError::all(errors).err()?)))).await
}

// --- [REVIEW]

pub(crate) async fn review<P>(
    target: ServiceTarget<'_>,
    instance: &Instance<P>,
    state: &Snapshot,
    includes: impl Fn(&Address) -> bool,
) -> Result<Vec<(Address, Result<ResourceObservation, DeploymentError>)>, DeploymentError> {
    let stored = *target.stored;
    let selected = instance.shares.iter().filter(|share| includes(&share.owner) && !stored.instance.credentials.revoked.contains(&share.native_name));
    let shares = selected.filter_map(|share| if let ShareKind::Bucket(policy) = &share.kind { Some((share, policy)) } else { None }).collect::<Vec<_>>();
    let desired = Desired {
        buckets: shares.iter().filter_map(|(share, policy)| Some((share.object(), management(share, policy)?))).collect(),
        users: shares.iter().filter_map(|(share, policy)| Some((share.native_name.as_str(), Some(grant(stored, share, policy).ok()?)))).collect(),
    };
    let Plan { mut buckets, mut users } = connected(target, async |server| Ok(server.plan(&desired, target.docker.concurrency).await?)).await?;
    let reviewed = shares.iter().filter_map(|(share, policy)| {
        let bucket = (!share.is_read()).then(|| buckets.remove(share.object())).flatten();
        let user = users.remove(share.native_name.as_str());
        (bucket.is_some() || user.is_some()).then(|| (share.owner.clone(), observation((share, policy), state, bucket, user)))
    });
    Ok(reviewed.collect())
}

fn observation(
    (share, policy): (&Share, &BucketPolicy),
    state: &Snapshot,
    bucket: Option<Result<BucketPlan, ProviderError>>,
    user: Option<Result<UserPlan<'_>, ProviderError>>,
) -> Result<ResourceObservation, DeploymentError> {
    let bucket = bucket.transpose()?;
    let deletes_objects = bucket.as_ref().is_some_and(BucketPlan::deletes_objects);
    let (bucket, changes) = bucket.map(|plan| (plan.observed, plan.changes)).unzip();
    let changes = changes.transpose()?.unwrap_or_default();
    let access = user.transpose()?.map_or_default(|plan| plan.differences);
    let changed = iter::chain(changes.iter().map(|change| &change.difference), &access).map(|difference| difference.field.to_string()).collect::<BTreeSet<_>>();
    let settings = bucket.iter().flatten().flat_map(|bucket| fields(&share.owner, Some(policy), state, bucket));
    let unfinished = changes.iter().map(|change| &change.difference).filter(|difference| difference.field == "unfinishedUploadDays" && matches!(bucket, Some(Some(_)))).cloned();
    let undeclared = unfinished
        .chain(access)
        .filter_map(|Difference { field, desired, observed }| Field::compared(field, [Reading::Unknown, desired.into(), Some(observed).filter(|value| !value.is_null()).into()]));
    let fields = BTreeMap::from([(Some(share.object().to_owned()), settings.chain(undeclared).collect())]);
    Ok(ResourceObservation {
        state: match &bucket {
            Some(None) => ObservedState::Absent,
            Some(Some(_)) | None => changed.into(),
        },
        effects: deletes_objects.then_some((Interruption::None, DataEffect::Deleted)),
        fields,
        ..
    })
}

pub(crate) fn fields(owner: &Address, declared: Option<&BucketPolicy>, state: &Snapshot, bucket: &Bucket) -> Vec<Field> {
    let recorded = state.work_of::<databases::Share>(owner).and_then(|share| if let ShareKind::Bucket(policy) = &share.kind { Some(policy) } else { None });
    let settings = bucket.settings();
    let expiration = |policy: &BucketPolicy| policy.expire.map(|days| NonZero::<u32>::from(days.0)).into_iter().collect::<BTreeSet<_>>();
    let compared = [
        Field::of("public", declared.map(|policy| policy.public), recorded.map(|policy| policy.public), settings.public),
        Field::of("origins", declared.map(|policy| &policy.origins), recorded.map(|policy| &policy.origins), settings.origins),
        Field::of("lock", declared.map(|policy| policy.lock), recorded.map(|policy| policy.lock), settings.object_lock.map(|lock| lock.mode.is_some())),
        Field::of("expirationDays", declared.map(expiration), recorded.map(expiration), settings.expiration_days),
    ];
    compared.into_iter().flatten().collect()
}
