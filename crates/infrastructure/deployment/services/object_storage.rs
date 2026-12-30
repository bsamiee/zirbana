use core::{convert::identity, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::grouped;
use zirbana::grant::{self, Terms};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Difference, ProviderError, Refusal, aws_sdk::AccessKey};
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_object_storage::container::{Container, Credentials, DiskSpace, Former, ServerConfig, Software, Storage};
use zirbana_object_storage::servers::{Access, BucketPlan, Desired, Engine, Failures, Grant, Management, Plan, Server, UserPlan};
use zirbana_object_storage::{PORT, buckets::Bucket};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::exchange::{Effect, Stage, Task};

use super::containers::ServiceLifetime;
use super::traefik::{Front, Overwrites};
use super::{ServiceTarget, ShareRequest, bucket_spec};
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::errors::class::FailureClass;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, ServedObject};
use crate::state::record::{self, Authority, InstanceRecord, MemberRecord, Record, draw};
use crate::state::work::{Resource, databases};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const CHANGES_WITHIN: Duration = Duration::from_secs(90);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Outcome<'request> {
    pub(super) locked: BTreeSet<String>,
    pub(super) refused: BTreeMap<&'request str, DeploymentError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) fn ready(engine: Engine) -> (NonZero<u16>, Ready<NonZero<u16>>) { (PORT, Ready { probe: Probe::Exec(engine.healthcheck(PORT)), .. }) }

pub(super) fn container(target: ServiceTarget<'_>, engine: Engine, image: PinnedImage, memory: Option<Size>, lifetime: ServiceLifetime<'_>) -> Result<ContainerSpec, DeploymentError> {
    let ServiceTarget { project, stored, .. } = target;
    let software = match engine {
        Engine::Seaweedfs => Software::Seaweedfs { administrator: administrator(*stored)?, former: former_administrator(*stored), memory_target: memory.map(|Size(bytes)| bytes) },
        Engine::Rustfs => Software::Rustfs,
    };
    let config = ServerConfig {
        software,
        encryption_key: stored.secret(Generated::KeyEncryptionKey)?,
        storage: lifetime.volume(target.container()).map_or(Storage::Disposable, |volume| Storage::Durable { volume: Some(volume) }),
        stop_timeout: Stop::GRACE,
        settings: stored.instance.startup.iter().map(|(name, value)| (name.clone(), value.to_string())).collect(),
        ..
    };
    Ok(config.container(project, stored.name.as_ref(), image, None)?)
}

// --- [ENTRANCES]

pub(super) fn front(stored: MemberRecord<'_>, overwrites: Overwrites) -> Result<Front<'_>, RecordError> { Ok(Front { name: stored.name, listen: stored.port(PORT)?, upstream: PORT, overwrites, .. }) }

impl Record {
    pub(crate) fn fronts(&self, machine: Option<&Name>, overwrites: Overwrites, includes: impl Fn(&Name) -> bool) -> Vec<Front<'_>> {
        self.proxied().filter(|name| includes(name)).filter_map(|name| front(self.member(name, machine).ok()?, overwrites).ok()).collect()
    }
}

// --- [ADMINISTRATION]

fn access_key<'stored>(read: impl Fn(Generated) -> Result<&'stored SecretString, RecordError>) -> Result<AccessKey<'stored>, RecordError> {
    Ok(AccessKey { id: read(Generated::AccessKeyId)?.expose_secret(), secret: read(Generated::SecretAccessKey)?.expose_secret(), session_token: None })
}

fn administrator(stored: InstanceRecord<'_>) -> Result<AccessKey<'_>, RecordError> { access_key(|word| stored.secret(word)) }

fn former_administrator(stored: InstanceRecord<'_>) -> Option<AccessKey<'_>> {
    match stored.instance.credentials.former_administrator.as_ref()? {
        Authority::Bucket(key) => Some(key.access()),
        Authority::Login(_) => None,
    }
}

fn server<'target>(target: ServiceTarget<'target>, container: &'target str) -> Result<Container<'target>, DeploymentError> {
    match &target.stored.ownership()?.engine {
        record::Engine::ObjectStorage(engine) =>
            Ok(Container { docker: target.docker, namespace: &target.project.namespace, name: container, engine: *engine, proxy: Some(target.stored.port(PORT)?) }),
        engine => Err(DeploymentError::Unsupported { target: target.stored.name.clone(), reason: format!("{engine} keeps no buckets") }),
    }
}

pub(crate) async fn connected<T>(target: ServiceTarget<'_>, work: impl AsyncFnOnce(Server) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let name = target.container();
    let container = server(target, &name)?;
    match container.connected(administrator(*target.stored)?, CHANGES_WITHIN, work).await {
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

pub(super) async fn recover(docker: &Docker, project: &Project, engine: Engine, unit: &str) -> Result<BTreeMap<Generated, SecretString>, DeploymentError> {
    let Credentials { encryption_key, administrator } = Container { docker, namespace: &project.namespace, name: unit, engine, .. }.credentials().await?;
    let (id, secret) =
        administrator.map_or_else(|| (draw(Generated::AccessKeyId, &mut UnwrapErr(SysRng)), draw(Generated::SecretAccessKey, &mut UnwrapErr(SysRng))), |(id, secret)| (id.into(), secret));
    Ok([(Generated::KeyEncryptionKey, encryption_key), (Generated::AccessKeyId, id), (Generated::SecretAccessKey, secret)].into())
}

pub(crate) async fn change_administrator(target: ServiceTarget<'_>, active: AccessKey<'_>, former: Option<Former<'_>>) -> Result<(), DeploymentError> {
    Ok(server(target, &target.container())?.change_administrator(active, former, CHANGES_WITHIN).await?)
}

// --- [BUCKETS]

pub(super) async fn others(target: ServiceTarget<'_>, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    connected(target, async |server| Ok(server.storage().bucket_names().await?.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())).await
}

pub(super) async fn dispose(target: ServiceTarget<'_>, name: &str) -> Result<(), DeploymentError> { connected(target, async |server| Ok(server.remove(name, [name]).await?)).await }

pub(crate) async fn rotate(target: ServiceTarget<'_>, (user, bucket): (&str, &str), key: AccessKey<'_>, former: Option<&str>, dormant: bool) -> Result<(), DeploymentError> {
    connected(target, async |server| match server.rotate(user, bucket, key, former).await {
        Err(error) if dormant && error.refusal() == Some(Refusal::Absent) => Ok(()),
        rotated => Ok(rotated?),
    })
    .await
}

fn management(share: &Share, policy: &BucketPolicy) -> Option<Management> {
    match &share.origin {
        Origin::Create => Some(Management::Create(bucket_spec(policy))),
        Origin::Adopt(_) => Some(Management::Adopt(bucket_spec(policy))),
        Origin::Existing(_) => None,
    }
}

fn grant<'share>(stored: InstanceRecord<'share>, share: &'share Share, policy: &BucketPolicy) -> Result<Grant<'share>, RecordError> {
    let user = share.native_name.as_str();
    let access = if share.is_read() && policy.lock { Access::Append } else { Access::Write };
    let former = stored.instance.credentials.overlapping_keys.get(user).map(ExposeSecret::expose_secret);
    Ok(Grant { bucket: share.object(), access, key: access_key(|word| stored.credential(user, word))?, former })
}

pub(super) async fn reconcile<'request>(
    target: ServiceTarget<'request>,
    requests: &'request [ShareRequest<'_>],
    consumers: BTreeMap<&'request str, Grant<'request>>,
    retires: bool,
) -> Result<Outcome<'request>, DeploymentError> {
    let (stored, ownership) = (target.stored.instance, target.stored.ownership()?);
    change_administrator(target, administrator(*target.stored)?, former_administrator(*target.stored).map(Former::Overlapping)).await?;

    let is_open = |user: &str| !stored.credentials.revoked.contains(user);
    let selected = requests.iter().filter(|request| request.is_selected && is_open(&request.share.native_name));
    let shares = selected.filter_map(|request| if let ShareKind::Bucket(policy) = &request.share.kind { Some((request.share, policy)) } else { None }).collect::<Vec<_>>();
    let managed = shares.iter().filter_map(|(share, policy)| Some((share.object(), management(share, policy)?)));
    let granted = shares.iter().map(|(share, policy)| Ok((share.native_name.as_str(), Some(grant(*target.stored, share, policy)?))));
    let granted = granted.collect::<Result<BTreeMap<_, _>, RecordError>>()?;

    let declared = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
    let recorded = iter::chain(stored.shares.keys(), ownership.shares.keys().filter(|_| retires)).map(String::as_str);
    let leaving = recorded.filter(|user| !declared.contains(user) && is_open(user)).collect::<BTreeSet<_>>();
    let relinquished = leaving.iter().filter(|user| ownership.shares.contains_key(**user)).map(|user| (*user, Management::Relinquish));
    let others = consumers.keys().copied().collect::<BTreeSet<_>>();
    let users = leaving.iter().map(|user| (*user, None)).chain(granted).chain(consumers.into_iter().map(|(user, grant)| (user, Some(grant))));
    let desired = Desired { buckets: relinquished.chain(managed).collect(), users: users.collect() };

    let (locked, Failures { buckets, users }) = connected(target, async |server| {
        let plan = server.plan(&desired, target.bound).await?;
        let locked = plan.locked().map(str::to_owned).collect();
        Ok((locked, server.apply(plan, target.bound).await))
    })
    .await?;
    let missing = buckets.keys().copied().collect::<BTreeSet<_>>();
    let users = users.into_iter().filter(|(name, error)| !others.contains(name) && (error.refusal() != Some(Refusal::Absent) || !missing.contains(name)));
    let buckets = buckets.into_iter().map(|(name, errors)| (name, [DeploymentError::from(errors).during(format!("change bucket {name}"))]));
    let users = users.map(|(name, error)| (name, [DeploymentError::from(error).during(format!("change the access of `{name}`"))]));
    let refused = grouped::<_, _, Vec<_>>(buckets.chain(users)).into_iter().filter_map(|(name, errors)| Some((name, DeploymentError::all(errors).err()?)));
    Ok(Outcome { locked, refused: explained(target, refused).await? })
}

async fn explained<K: Ord>(target: ServiceTarget<'_>, refused: impl Iterator<Item = (K, DeploymentError)>) -> Result<BTreeMap<K, DeploymentError>, DeploymentError> {
    let unit = target.container();
    let container = server(target, &unit)?;
    Ok(stream::iter(refused).map(async |(name, failure)| (name, with_disk(container, failure).await)).buffered(target.bound.get()).collect().await)
}

// --- [CONSUMERS]

impl Snapshot {
    pub(super) fn lent_buckets(&self, instance: &Name) -> BTreeMap<&str, Grant<'_>> {
        let standing = self.lent_logins(instance).filter(|(.., login)| login.stage != Stage::Ending);
        standing.filter_map(|(object, lease, login)| lent(object, &lease.terms, login.credential.as_ref()?)).collect()
    }
}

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
        let issued = server.apply(server.plan(&desired, target.bound).await?, target.bound).await;
        let revoking = stream::iter(ending).map(async |(user, Grant { key, .. })| Some((user, server.revoke(user, key).await.err()?)));
        Ok((issued, revoking.buffer_unordered(target.bound.get()).collect::<Vec<_>>().await))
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
    let Plan { mut buckets, mut users } = connected(target, async |server| Ok(server.plan(&desired, target.bound).await?)).await?;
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
    let (bucket, changes, deletes_objects) = match bucket.transpose()? {
        Some(BucketPlan { observed, differences, deletes_objects, .. }) => (Some(observed), differences?, deletes_objects),
        None => (None, Vec::new(), false),
    };
    let access = user.transpose()?.map_or_default(|plan| plan.differences);
    let changed = iter::chain(&changes, &access).map(|difference| difference.field.to_string()).collect::<BTreeSet<_>>();
    let settings = bucket.iter().flatten().flat_map(|bucket| fields(&share.owner, Some(policy), state, bucket));
    let access =
        access.into_iter().filter_map(|Difference { field, desired, observed }| Field::compared(field, [Reading::Unknown, desired.into(), Some(observed).filter(|value| !value.is_null()).into()]));
    let fields = BTreeMap::from([(Some(share.object().to_owned()), settings.chain(access).collect())]);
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
    let recorded = state.work(owner).and_then(databases::Share::work).and_then(|share| if let databases::ShareSettings::Bucket(policy) = &share.settings { Some(policy) } else { None });
    let compare = |field: &str, read: &dyn Fn(&BucketPolicy) -> Value, observed: Reading| {
        let [declared, recorded] = [declared, recorded].map(|policy| Reading::known(policy.map(read)));
        Field::compared(field, [declared, recorded, observed])
    };
    let settings = bucket.settings();
    let expiration = |policy: &BucketPolicy| json!(policy.expire.map(|days| NonZero::<u32>::from(days.0)).into_iter().collect::<BTreeSet<_>>());
    let compared = [
        compare("public", &|policy| json!(policy.public), Reading::known(settings.public)),
        compare("origins", &|policy| json!(policy.origins), Reading::known(settings.origins)),
        compare("lock", &|policy| json!(policy.lock), Reading::known(settings.object_lock.map(|lock| lock.mode.is_some()))),
        compare("expirationDays", &expiration, Reading::known(settings.expiration_days)),
    ];
    compared.into_iter().flatten().collect()
}
