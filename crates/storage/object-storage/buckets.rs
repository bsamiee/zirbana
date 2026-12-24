use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_s3::operation::create_bucket::CreateBucketError;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CreateBucketConfiguration, DefaultRetention, ObjectLockConfiguration, ObjectLockRetentionMode, ObjectOwnership,
    PublicAccessBlockConfiguration, Tag, VersioningConfiguration,
};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use uuid::Uuid;
use validated::Validated;
use zirbana_accounts::{Discovery, Identity, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};

use self::access::{Access, PolicyChange, opened, public_read_change};
use self::lifecycle::{RuleChange, expiration_change, expiration_days};
use self::retention::{RETAINED_DAYS, default_retention, is_enabled, needs_retention};
use crate::client::{Management, ObjectStorage, has_code, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub(crate) mod backblaze;
pub(crate) mod cloudflare;
pub mod lifecycle;
mod retention;

// --- [VALUES] --------------------------------------------------------------------------

const MAXIMUM_RETENTION_DAYS: u32 = 36_500;

const CONCURRENT_READS: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BucketSpec {
    pub public: bool,
    pub versioned: Option<bool>,
    pub expiration_days: Option<NonZero<u32>>,
    pub append_only: bool,
}

impl BucketSpec {
    fn retention_days(self) -> Option<u32> { self.append_only.then(|| self.expiration_days.map_or(MAXIMUM_RETENTION_DAYS, |days| days.get().min(MAXIMUM_RETENTION_DAYS))) }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BucketChange {
    PutPublicAccessBlock(PublicAccessBlockConfiguration),
    ChangePolicy(PolicyChange),
    SetPublic(bool),
    PutVersioning(BucketVersioningStatus),
    PutObjectLock { retention_days: Option<u32> },
    RetainVersions { days: u32 },
    ChangeLifecycle(RuleChange),
}

#[derive(Debug, Default)]
pub struct Bucket {
    pub access: Result<Access, ProviderError> = Ok(Access::Policy(None)),
    pub public_access_block: Result<Option<PublicAccessBlockConfiguration>, ProviderError> = Ok(None),
    pub versioning: Result<Option<BucketVersioningStatus>, ProviderError> = Ok(None),
    pub lifecycle: Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> = Ok(None),
    pub object_lock: Result<Option<ObjectLockConfiguration>, ProviderError> = Ok(None),
    pub retained_days: Result<Option<u32>, ProviderError> = Ok(None),
    pub encryption: Result<BTreeSet<String>, ProviderError> = Ok(BTreeSet::new()),
}

impl Resource for Bucket {
    type Change<'input> = BucketSpec;
    type Request<'input> = (&'input str, BucketSpec);

    fn compare(found: &Observation<Self>, change: &BucketSpec, provider: Provider) -> Standing {
        match found.observed.changes(&found.identity.id, Some(*change), provider) {
            Ok(changes) if changes.is_empty() => Standing::Settled,
            Ok(_) => Standing::Differs,
            Err(errors) => Standing::Refused(errors.first().refusal().unwrap_or(Refusal::Invalid("the store cannot represent the settings"))),
        }
    }
}

impl Bucket {
    pub fn changes(&self, name: &str, spec: Option<BucketSpec>, provider: Provider) -> Result<Vec<BucketChange>, NEVec<ProviderError>> {
        let refused = |refusal: Refusal| provider.refuse(name, refusal);
        let stated = spec.unwrap_or_default();
        let access = || match known(&self.access, stated.public).map_err(refused)? {
            None => Ok(Vec::new()),
            Some(Access::Switch(is_public)) => Ok((*is_public != stated.public).then_some(BucketChange::SetPublic(stated.public)).into_iter().collect()),
            Some(Access::Policy(policy)) => {
                let policy = public_read_change(policy.as_ref(), name, spec.map(|wanted| wanted.public), provider)?.map(BucketChange::ChangePolicy);
                let block = self.public_access_block.as_ref().ok().and_then(Option::as_ref).filter(|_| stated.public);
                Ok(opened(block).map(BucketChange::PutPublicAccessBlock).into_iter().chain(policy).collect())
            }
        };
        let settings = || {
            let status = known(&self.versioning, stated.versioned.is_some()).map_err(refused)?.map(Option::as_ref);
            let lock = known(&self.object_lock, stated.append_only).map_err(refused)?.and_then(Option::as_ref);
            let retained_days = known(&self.retained_days, stated.append_only).map_err(refused)?.copied().flatten();
            let (is_locked, retention) = (is_enabled(lock), stated.retention_days());
            let versioning = match (if stated.append_only { Some(true) } else { stated.versioned }, status) {
                (Some(true), Some(held)) if !is_locked && held != Some(&BucketVersioningStatus::Enabled) => Some(BucketVersioningStatus::Enabled),
                (Some(false), Some(Some(BucketVersioningStatus::Enabled))) => Some(BucketVersioningStatus::Suspended),
                _ => None,
            };
            let changes_default = spec.is_some() && needs_retention(lock, retention);
            let sweep = retention.filter(|days| changes_default || retained_days != Some(*days));
            let noncurrent_days = match status {
                None => None,
                Some(_) if stated.append_only => stated.expiration_days,
                Some(_) if is_locked && spec.is_some() => Some(NonZero::<u32>::MIN),
                Some(held) => stated.expiration_days.filter(|_| held == Some(&BucketVersioningStatus::Enabled)),
            };
            let held = known(&self.lifecycle, stated.expiration_days.is_some()).map_err(refused)?;
            let expiry = held.map(|held| expiration_change(held.as_ref(), stated.expiration_days, noncurrent_days, provider)).transpose()?.flatten();
            let retained = changes_default.then_some(BucketChange::PutObjectLock { retention_days: retention });
            let changes = iter::chain(versioning.map(BucketChange::PutVersioning), retained).chain(sweep.map(|days| BucketChange::RetainVersions { days }));
            Ok(changes.chain(expiry.map(BucketChange::ChangeLifecycle)).collect::<Vec<_>>())
        };
        Validated::from(access()).map2(Validated::from(settings()), |access, settings| [access, settings].concat()).ok()
    }

    #[must_use]
    pub fn is_public(&self) -> Option<bool> {
        let is_restricted = self.public_access_block.as_ref().ok().and_then(Option::as_ref).is_some_and(|block| block.restrict_public_buckets == Some(true));
        self.access.as_ref().ok().map(|access| access.is_public() && !is_restricted)
    }

    #[must_use]
    pub fn expiration_days(&self) -> (BTreeSet<u32>, BTreeSet<&'static str>) { self.lifecycle.as_ref().ok().and_then(Option::as_ref).map_or_default(expiration_days) }

    pub fn unread(&self) -> impl Iterator<Item = &ProviderError> {
        let failures = [
            self.access.as_ref().err(),
            self.public_access_block.as_ref().err(),
            self.versioning.as_ref().err(),
            self.lifecycle.as_ref().err(),
            self.object_lock.as_ref().err(),
            self.retained_days.as_ref().err(),
            self.encryption.as_ref().err(),
        ];
        failures.into_iter().flatten().filter(|error| !is_unsupported(error))
    }

    fn version_status(&self) -> Option<&str> { self.versioning.as_ref().ok().map(|status| status.as_ref().map_or("Unversioned", BucketVersioningStatus::as_str)) }
}

impl fmt::Display for Bucket {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        line.write_str("accessible")?;
        self.version_status().iter().try_for_each(|status| write!(line, ", versioning {status}"))?;
        self.is_public().iter().try_for_each(|public| write!(line, ", public {public}"))?;
        let (days, notes) = self.expiration_days();
        (!days.is_empty()).then(|| write!(line, ", expires after [{}] days", days.iter().format(", "))).transpose()?;
        self.object_lock.iter().try_for_each(|lock| write!(line, ", object lock {}", is_enabled(lock.as_ref())))?;
        notes.iter().try_for_each(|note| write!(line, "\n  unresolved: {note}"))?;
        self.unread().try_for_each(|error| write!(line, "\n  unresolved: {error}"))
    }
}

impl Serialize for Bucket {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        let (days, notes) = self.expiration_days();
        let lock = self.object_lock.as_ref().ok().map(|lock| {
            let held = default_retention(lock.as_ref());
            let mode = held.and_then(DefaultRetention::mode).map(ObjectLockRetentionMode::as_str);
            json!({ "enabled": is_enabled(lock.as_ref()), "mode": mode, "days": held.and_then(DefaultRetention::days), "years": held.and_then(DefaultRetention::years) })
        });
        let block = self.public_access_block.as_ref().ok().map(|block| {
            let states = |flag: fn(&PublicAccessBlockConfiguration) -> Option<bool>| block.as_ref().map_or(Some(false), flag);
            json!({
                "blockPublicAcls": states(|held| held.block_public_acls), "ignorePublicAcls": states(|held| held.ignore_public_acls),
                "blockPublicPolicy": states(|held| held.block_public_policy), "restrictPublicBuckets": states(|held| held.restrict_public_buckets)
            })
        });
        let unresolved = self.unread().map(ToString::to_string).chain(notes.into_iter().map(str::to_owned)).collect::<Vec<_>>();
        json!({
            "versioning": self.version_status(), "public": self.is_public(), "expirationDays": days, "objectLock": lock,
            "publicAccessBlock": block, "encryption": self.encryption.as_ref().ok(), "unresolved": unresolved
        })
        .serialize(serializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let head = match self.s3.head_bucket().bucket(name).send().await {
            Err(error) if error.raw_response().is_some_and(|response| response.status().as_u16() == StatusCode::NOT_FOUND.as_u16()) => return Ok(None),
            answer => answer.map_err(self.read_error("find the bucket, which answers alike when it is missing, denied or in another region"))?,
        };
        let settings = futures::future::join3(self.policy(name), self.public_access_block(name), self.lifecycle(name));
        let locks = futures::future::join4(self.versioning(name), self.encryption(name), self.object_lock(name), self.tags(name));
        let ((policy, public_access_block, lifecycle), (versioning, encryption, object_lock, tags)) = Box::pin(futures::future::join(settings, locks)).await;
        let owner = tags.as_ref().ok().and_then(|tags| Owner::among(tags.iter().map(|tag| (tag.key(), tag.value()))));
        let retained_days = tags.and_then(|tags| {
            let marked = tags.iter().find(|tag| tag.key() == RETAINED_DAYS).map(|tag| tag.value().parse());
            marked.transpose().map_err(ProviderError::sdk(self.provider, "read the retention recorded in the bucket's tags"))
        });
        let observed = Bucket { access: policy.map(Access::Policy), public_access_block, versioning, lifecycle, object_lock, retained_days, encryption };
        let location = Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, name, owner, true, observed) }))
    }

    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        const VERSIONING: &str = "write the bucket's versioning";
        match &self.management {
            Management::Cloudflare(account) => return account.change(self, name, change).await,
            Management::Backblaze(session) => return session.change(self, name, change).await,
            Management::S3 => {}
        }
        match change {
            BucketChange::PutPublicAccessBlock(block) => {
                let request = self.s3.put_public_access_block().bucket(name).public_access_block_configuration(block.clone());
                request.send().await.map(drop).map_err(self.write_error("open the bucket to a public policy"))
            }
            BucketChange::ChangePolicy(change) => self.change_policy(name, change).await,
            BucketChange::SetPublic(_) => Err(self.provider.refuse(name, Refusal::Unsupported("its policy decides who reads it"))),
            BucketChange::PutVersioning(status) => {
                let request = self.s3.put_bucket_versioning().bucket(name).versioning_configuration(VersioningConfiguration::builder().status(status.clone()).build());
                match request.send().await {
                    Err(error) if has_code(&error, "InvalidBucketState") => Err(self.read_error(VERSIONING)(error)),
                    answer => answer.map(drop).map_err(self.write_error(VERSIONING)),
                }
            }
            BucketChange::PutObjectLock { retention_days } => self.set_default_retention(name, *retention_days).await,
            BucketChange::RetainVersions { days } => {
                self.retain_versions(name, *days).await?;
                self.tag(name, RETAINED_DAYS, Some(days.to_string())).await
            }
            BucketChange::ChangeLifecycle(change) => self.change_lifecycle(name, change).await,
        }
    }

    async fn is_held(&self, name: &str, owner: Uuid) -> Result<bool, ProviderError> {
        match self.find(Lookup::Id(name)).await? {
            Some(found) if !found.is_owned_by(owner) => Err(self.provider.refuse(name, Refusal::State("the account already has a bucket with the name"))),
            found => Ok(found.is_some()),
        }
    }

    async fn versioning(&self, name: &str) -> Result<Option<BucketVersioningStatus>, ProviderError> {
        self.s3.get_bucket_versioning().bucket(name).send().await.map(|answer| answer.status).map_err(self.read_error("read the bucket's versioning"))
    }

    async fn encryption(&self, name: &str) -> Result<BTreeSet<String>, ProviderError> {
        let answer = self.s3.get_bucket_encryption().bucket(name).send().await;
        let held = self.setting(answer, "ServerSideEncryptionConfigurationNotFoundError", "read the bucket's encryption")?;
        let rules = held.and_then(|held| held.server_side_encryption_configuration).into_iter().flat_map(|configuration| configuration.rules);
        Ok(rules.filter_map(|rule| Some(rule.apply_server_side_encryption_by_default?.sse_algorithm.as_str().to_owned())).collect())
    }

    async fn listed(&self, prefix: Option<&str>) -> Result<Vec<types::Bucket>, ProviderError> {
        let pages = self.s3.list_buckets().set_prefix(prefix.map(str::to_owned)).into_paginator().items().send();
        pages.try_collect().await.map_err(self.read_error("list the buckets of the account"))
    }

    fn identified(&self, found: Observation<Bucket>, native: &types::Bucket) -> Observation<Bucket> {
        let created = native.creation_date().filter(|_| self.provider != Provider::Aws).map(ToString::to_string);
        Observation { identity: Identity { immutable: created.unwrap_or(found.identity.immutable), ..found.identity }, ..found }
    }
}

#[async_trait]
impl Scope for ObjectStorage {
    fn provider(&self) -> Provider { self.provider }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        match &self.management {
            Management::Cloudflare(account) => return Ok(Some(account.id.clone())),
            Management::Backblaze(session) => return Ok(Some(session.account.clone())),
            Management::S3 => {}
        }
        let answer = self.s3.list_buckets().max_buckets(1).send().await.map_err(self.read_error("identify the account"))?;
        Ok(answer.owner.and_then(|owner| owner.id))
    }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl Supplier<Bucket> for ObjectStorage {
    fn list(&self) -> Discovery<'_, Bucket> {
        match &self.management {
            Management::Cloudflare(account) => return account.list(self),
            Management::Backblaze(session) => return session.list(self),
            Management::S3 => {}
        }
        let read = async |native: types::Bucket| {
            let region = Location { region: native.bucket_region.clone(), zone: None };
            let found = self.at(&region).bucket(native.name().unwrap_or_default()).await?;
            Ok(found.map(|found| self.identified(found, &native)))
        };
        let buckets = stream::once(self.listed(None)).map_ok(move |buckets| stream::iter(buckets).map(read).buffered(CONCURRENT_READS));
        buckets.try_flatten().try_filter_map(async |found| Ok(found)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return lookup.select(self.provider, self.list()).await };
        match (&self.management, self.provider) {
            (Management::Cloudflare(account), _) => account.find(self, name).await,
            (Management::Backblaze(session), _) => session.find(self, name).await,
            (Management::S3, Provider::Aws) => self.bucket(name).await,
            (Management::S3, _) => {
                let Some(found) = self.bucket(name).await? else { return Ok(None) };
                let native = self.listed(Some(name)).await?.into_iter().find(|native| native.name() == Some(name));
                Ok(native.map(|native| self.identified(found, &native)))
            }
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, (name, spec): (&str, BucketSpec), owner: Uuid) -> Result<Submission, ProviderError> {
        const CREATE: &str = "create the bucket";
        match &self.management {
            _ if self.is_held(name, owner).await? => return Ok(Submission::new(name, None)),
            Management::Cloudflare(account) => return account.create(name).await.map(|()| Submission::new(name, None)),
            Management::Backblaze(session) => return session.create(name, spec, owner).await.map(|()| Submission::new(name, None)),
            Management::S3 => {}
        }
        let is_marked = self.marks();
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(ProviderError::sdk(self.provider, CREATE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, "auto" | "us-east-1"));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration).set_object_lock_enabled_for_bucket(spec.append_only.then_some(true));
        match request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).send().await {
            Err(conflict) if conflict.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) =>
                self.is_held(name, owner).await?.then(|| Submission::new(name, None)).ok_or_else(|| self.write_error(CREATE)(conflict)),
            Err(conflict) if conflict.as_service_error().is_some_and(CreateBucketError::is_bucket_already_exists) => Err(self.read_error(CREATE)(conflict)),
            answer => answer.map(|_| Submission::new(name, None)).map_err(self.write_error(CREATE)),
        }
    }

    fn marks(&self) -> bool { matches!(self.provider, Provider::Aws | Provider::Backblaze) }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        match &self.management {
            Management::Backblaze(session) => session.record(&found.identity.id, Owner::KEY, Some(owner.to_string()), json!({})).await,
            Management::S3 | Management::Cloudflare(_) => self.at(&found.location).tag(&found.identity.id, Owner::KEY, Some(owner.to_string())).await,
        }
        .map(|()| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, change: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let storage = self.at(&found.location);
        let steps = found.observed.changes(&found.identity.id, Some(*change), self.provider);
        for step in steps.map_err(|errors| errors.into_iter().next().unwrap_or_else(|| self.provider.refuse(&found.identity.id, "its settings conflict")))? {
            storage.change_bucket(&found.identity.id, &step).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        const DELETE: &str = "delete the bucket";
        match &self.management {
            Management::Cloudflare(account) => return account.delete(found).await.map(|()| None),
            Management::Backblaze(session) => return session.delete(found).await.map(|()| None),
            Management::S3 => {}
        }
        match self.at(&found.location).s3.delete_bucket().bucket(&found.identity.id).send().await {
            Err(error) if has_code(&error, "NoSuchBucket") => Ok(None),
            Err(error) if has_code(&error, "BucketNotEmpty") => Err(self.read_error(DELETE)(error)),
            answer => answer.map(|_| None).map_err(self.write_error(DELETE)),
        }
    }
}

fn known<T>(setting: &Result<T, ProviderError>, is_needed: bool) -> Result<Option<&T>, Refusal> {
    match setting {
        Ok(value) => Ok(Some(value)),
        Err(error) if !is_unsupported(error) => Err(Refusal::State("a setting of the bucket was not read")),
        Err(_) if is_needed => Err(Refusal::Unsupported("the store has no such setting")),
        Err(_) => Ok(None),
    }
}
