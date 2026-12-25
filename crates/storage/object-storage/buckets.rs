use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::operation::create_bucket::CreateBucketError;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::operation::head_bucket::HeadBucketError;
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CreateBucketConfiguration, DefaultRetention, ObjectLockConfiguration, ObjectLockRetentionMode, ObjectOwnership,
    PublicAccessBlockConfiguration, Tag, VersioningConfiguration,
};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use uuid::Uuid;
use validated::Validated;
use zirbana_accounts::aws_sdk::ThrottledAlone;
use zirbana_accounts::{Discovery, Identity, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Standing, Submission, Supplier};

use self::access::{Access, CONTESTED, is_open, public_policies, public_read};
use self::lifecycle::{expiration_days, expiring, owned_days};
use self::retention::{default_retention, is_enabled};
use crate::client::{ObjectStorage, has_code, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod backblaze;
pub mod cloudflare;
pub mod lifecycle;
mod retention;

pub use self::retention::Retained;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASED_DAYS: NonZero<u32> = NonZero::<u32>::MIN;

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
    fn retention_days(self, provider: Provider) -> Option<u32> {
        let longest = match provider {
            Provider::Backblaze => 3_000,
            _ => 36_500,
        };
        self.append_only.then(|| self.expiration_days.map_or(longest, |days| days.get().min(longest)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketChange {
    SetPublic(bool),
    PutVersioning(BucketVersioningStatus),
    PutObjectLock { retention_days: Option<u32> },
    RetainVersions { days: u32 },
    Expire { days: Option<NonZero<u32>>, replaced_days: Option<NonZero<u32>> },
}

#[derive(Debug, Default)]
pub struct Bucket {
    pub access: Result<Access, ProviderError> = Ok(Access::Policy(None)),
    pub public_access_block: Result<Option<PublicAccessBlockConfiguration>, ProviderError> = Ok(None),
    pub versioning: Result<Option<BucketVersioningStatus>, ProviderError> = Ok(None),
    pub lifecycle: Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> = Ok(None),
    pub object_lock: Result<Option<ObjectLockConfiguration>, ProviderError> = Ok(None),
    pub retained: Result<Retained, ProviderError> = Ok(Retained { default_days: None, days: None, uploads_until: None }),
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
        let settings = Validated::from(self.setting_changes(name, spec, provider));
        Validated::from(self.access_change(name, spec, provider)).map2(settings, |access, settings| iter::chain(access, settings).collect()).ok()
    }

    fn access_change(&self, name: &str, spec: Option<BucketSpec>, provider: Provider) -> Result<Option<BucketChange>, ProviderError> {
        let refused = |refusal: Refusal| provider.refuse(name, refusal);
        let public = spec.is_some_and(|spec| spec.public);
        let is_changed = match known(&self.access, public).map_err(refused)? {
            None => false,
            Some(Access::Switch(is_public)) => *is_public != public,
            Some(Access::Policy(policy)) => {
                let block = known(&self.public_access_block, public && !is_lacking(&self.public_access_block)).map_err(refused)?.and_then(Option::as_ref);
                let merged = public_read(policy.as_ref(), name, public, provider)?;
                let is_contested = spec.is_some() && !public && is_open(merged.as_ref().or(policy.as_ref()));
                (!is_contested).ok_or_else(|| refused(Refusal::State(CONTESTED)))?;
                merged.is_some() || public && public_policies(block, false).is_some()
            }
        };
        Ok(is_changed.then_some(BucketChange::SetPublic(public)))
    }

    fn setting_changes(&self, name: &str, spec: Option<BucketSpec>, provider: Provider) -> Result<Vec<BucketChange>, ProviderError> {
        let refused = |refusal: Refusal| provider.refuse(name, refusal);
        let stated = spec.unwrap_or_default();
        let BucketSpec { versioned, expiration_days: days, append_only, .. } = stated;
        let lock = known(&self.object_lock, append_only).map_err(refused)?;
        let is_locked = lock.is_some_and(|lock| is_enabled(lock.as_ref()));
        let status = known(&self.versioning, versioned.is_some() || append_only && !is_locked && !is_lacking(&self.versioning)).map_err(refused)?;
        let retained = known(&self.retained, append_only).map_err(refused)?.copied().unwrap_or_default();
        let lifecycle = known(&self.lifecycle, days.is_some()).map_err(refused)?.map(Option::as_ref);
        let (held_days, held_replaced_days) = lifecycle.flatten().map_or_default(owned_days);

        let retention_days = stated.retention_days(provider);
        let versioning = match versioned.filter(|_| !append_only) {
            Some(false) if provider == Provider::Backblaze => Err(refused(Refusal::Unsupported("the store keeps the versions of every bucket"))),
            Some(false) if is_locked => Err(refused(Refusal::State("its object lock keeps every version"))),
            Some(false) => Ok(status.and_then(Option::as_ref).map(|_| BucketVersioningStatus::Suspended)),
            None if !append_only => Ok(status.cloned().flatten()),
            _ => Ok(status.map(|_| BucketVersioningStatus::Enabled)),
        }?;
        let has_versions = match status {
            None if is_lacking(&self.versioning) => Some(false),
            None => is_locked.then_some(true),
            Some(_) => Some(versioning.is_some()),
        };
        let was_released = held_replaced_days == Some(RELEASED_DAYS) && held_days != held_replaced_days && (is_locked || lock.is_none());
        let is_released = spec.is_some() && !append_only && versioned.is_none() && (was_released || is_locked && retained.default_days.is_some());
        let replaced_days = match has_versions {
            None => days.and(held_replaced_days),
            Some(false) => None,
            Some(true) if is_released => Some(RELEASED_DAYS),
            Some(true) => days,
        };

        let switched = versioning.filter(|wanted| status.and_then(Option::as_ref) != Some(wanted)).map(BucketChange::PutVersioning);
        let is_relocked = spec.is_some() && lock.is_some_and(|lock| retained.restated(lock.as_ref(), retention_days).is_some());
        let locked = is_relocked.then_some(BucketChange::PutObjectLock { retention_days });
        let swept = retention_days.filter(|wanted| is_relocked || retained.days != Some(*wanted)).map(|wanted| BucketChange::RetainVersions { days: wanted });
        let merged = lifecycle.map(|held| expiring(held, days, replaced_days, provider)).transpose()?.flatten();
        let expired = merged.map(|_| BucketChange::Expire { days, replaced_days });
        let ordered = if append_only { [switched, locked, swept, expired] } else { [switched, expired, locked, swept] };
        Ok(ordered.into_iter().flatten().collect())
    }

    fn required(&self, name: &str, spec: BucketSpec, provider: Provider) -> Result<Vec<BucketChange>, ProviderError> {
        self.changes(name, Some(spec), provider).map_err(|refused| refused.into_nonempty_iter().next().0)
    }

    #[must_use]
    pub fn is_public(&self) -> Option<bool> {
        let is_restricted = self.public_access_block.as_ref().ok().and_then(Option::as_ref).is_some_and(|block| block.restrict_public_buckets == Some(true));
        self.access.as_ref().ok().map(|access| access.is_public() && !is_restricted)
    }

    #[must_use]
    pub fn expiration_days(&self) -> BTreeSet<u32> { self.expirations().0 }

    pub fn unresolved(&self) -> impl Iterator<Item = String> {
        let failures = [
            self.access.as_ref().err(),
            self.public_access_block.as_ref().err(),
            self.versioning.as_ref().err(),
            self.lifecycle.as_ref().err(),
            self.object_lock.as_ref().err(),
            self.retained.as_ref().err(),
            self.encryption.as_ref().err(),
        ];
        let unread = failures.into_iter().flatten().filter(|error| !is_unsupported(error)).map(|error| Report::new(error).to_string());
        unread.chain(self.expirations().1.into_iter().map(str::to_owned))
    }

    fn expirations(&self) -> (BTreeSet<u32>, BTreeSet<&'static str>) { self.lifecycle.as_ref().ok().and_then(Option::as_ref).map_or_default(expiration_days) }

    fn version_status(&self) -> Option<&str> { self.versioning.as_ref().ok().map(|status| status.as_ref().map_or("Unversioned", BucketVersioningStatus::as_str)) }
}

impl fmt::Display for Bucket {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        line.write_str("accessible")?;
        self.version_status().iter().try_for_each(|status| write!(line, ", versioning {status}"))?;
        self.is_public().iter().try_for_each(|public| write!(line, ", public {public}"))?;
        let days = self.expiration_days();
        (!days.is_empty()).then(|| write!(line, ", expires after [{}] days", days.iter().format(", "))).transpose()?;
        self.object_lock.iter().try_for_each(|lock| write!(line, ", object lock {}", is_enabled(lock.as_ref())))?;
        self.unresolved().try_for_each(|note| write!(line, "\n  unresolved: {note}"))
    }
}

impl Serialize for Bucket {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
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
        json!({
            "versioning": self.version_status(), "public": self.is_public(), "expirationDays": self.expiration_days(), "objectLock": lock,
            "publicAccessBlock": block, "encryption": self.encryption.as_ref().ok(), "unresolved": self.unresolved().collect::<Vec<_>>()
        })
        .serialize(serializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn bucket_names(&self) -> Result<BTreeSet<String>, ProviderError> { Ok(self.listed(None).await?.into_iter().filter_map(|bucket| bucket.name).collect()) }

    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        const FIND: &str = "find the bucket, which answers alike when it is missing and when it is denied";
        let head = self.s3.head_bucket().bucket(name).send();
        let settings = futures::future::join4(self.policy(name), self.public_access_block(name), self.versioning(name), self.lifecycle(name));
        let marks = futures::future::join3(self.object_lock(name), self.tags(name), self.encryption(name));
        let (head, (policy, public_access_block, versioning, lifecycle), (object_lock, tags, encryption)) = Box::pin(futures::future::join3(head, settings, marks)).await;
        let head = match head {
            Err(error) if error.as_service_error().is_some_and(HeadBucketError::is_not_found) => return Ok(None),
            Err(error) if let Some(region) = self.elsewhere(&error) => return Box::pin(self.at(&Location { region: Some(region), zone: None }).bucket(name)).await,
            head => head.map_err(|error| ProviderError::unread(name)(self.read_error(FIND)(error)))?,
        };
        let owner = tags.as_ref().ok().and_then(|tags| Owner::among(tags.iter().map(|tag| (tag.key(), tag.value()))));
        let retained = tags.and_then(|tags| Retained::read(self.provider, tags.iter().map(|tag| (tag.key(), tag.value()))));
        let observed = Bucket { access: policy.map(Access::Policy), public_access_block, versioning, lifecycle, object_lock, retained, encryption };
        let location = Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, name, owner, true, observed) }))
    }

    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        const VERSIONING: &str = "write the bucket's versioning";
        match change {
            BucketChange::SetPublic(public) => self.set_public(name, *public).await,
            BucketChange::PutVersioning(status) => {
                let request = self.s3.put_bucket_versioning().bucket(name).versioning_configuration(VersioningConfiguration::builder().status(status.clone()).build());
                match request.send().await {
                    Err(error) if has_code(&error, "InvalidBucketState") => Err(self.read_error(VERSIONING)(error)),
                    answer => answer.map(drop).map_err(self.write_error(VERSIONING)),
                }
            }
            BucketChange::PutObjectLock { retention_days } => self.set_default_retention(name, *retention_days).await,
            BucketChange::RetainVersions { days } => self.retain_versions(name, *days, self.retained(name).await?, async |held: Retained| self.tag(name, &held.marks()).await).await,
            BucketChange::Expire { days, replaced_days } => self.expire(name, *days, *replaced_days).await,
        }
    }

    fn elsewhere(&self, error: &SdkError<HeadBucketError>) -> Option<String> {
        let region = error.raw_response()?.headers().get("x-amz-bucket-region")?;
        self.s3.config().region().is_none_or(|held| held.as_ref() != region).then(|| region.to_owned())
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
        const PAGE: i32 = 10_000;
        let region = self.location.region.clone().filter(|_| self.provider == Provider::Aws);
        let pages = self.s3.list_buckets().set_prefix(prefix.map(str::to_owned)).set_bucket_region(region).into_paginator().page_size(PAGE).items().send();
        pages.try_collect().await.map_err(self.read_error("list the buckets of the account"))
    }

    async fn read_listed(&self, native: types::Bucket) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let region = Location { region: native.bucket_region.clone(), zone: None };
        let found = self.at(&region).bucket(native.name().unwrap_or_default()).await?;
        Ok(found.map(|found| self.identified(&native, found)))
    }

    fn identified(&self, native: &types::Bucket, found: Observation<Bucket>) -> Observation<Bucket> {
        let created = native.creation_date().filter(|_| self.provider != Provider::Aws).map(ToString::to_string);
        Observation { identity: Identity { immutable: created.unwrap_or(found.identity.immutable), ..found.identity }, ..found }
    }
}

#[async_trait]
impl Scope for ObjectStorage {
    fn provider(&self) -> Provider { self.provider }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        let answer = self.s3.list_buckets().max_buckets(1).send().await.map_err(self.read_error("identify the account"))?;
        Ok(answer.owner.and_then(|owner| owner.id))
    }
}

#[async_trait]
impl Supplier<Bucket> for ObjectStorage {
    fn list(&self) -> Discovery<'_, Bucket> {
        let buckets = stream::once(self.listed(None)).map_ok(|buckets| stream::iter(buckets).map(|native| self.read_listed(native)).buffered(CONCURRENT_READS));
        buckets.try_flatten().try_filter_map(async |found| Ok(found)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match (lookup, self.provider) {
            (Lookup::Owner(_), _) => lookup.select(self.provider, self.list()).await,
            (Lookup::Id(name), Provider::Aws) => self.bucket(name).await,
            (Lookup::Id(name), _) => {
                let (listed, found) = futures::future::join(self.listed(Some(name)), self.bucket(name)).await;
                match listed?.iter().find(|native| native.name() == Some(name)) {
                    Some(native) => Ok(found?.map(|found| self.identified(native, found))),
                    None => Ok(None),
                }
            }
        }
    }

    async fn recover(&self, (name, _): &(&str, BucketSpec), _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): (&str, BucketSpec), owner: Uuid) -> Result<Submission, ProviderError> {
        const CREATE: &str = "create the bucket";
        if is_made(self, name, owner).await? {
            return Ok(Submission::new(name, None));
        }
        let is_marked = self.marks();
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(ProviderError::sdk(self.provider, CREATE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, "auto" | "us-east-1"));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration).set_object_lock_enabled_for_bucket(spec.append_only.then_some(true));
        let once = request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).customize().config_override(Builder::new().retry_classifier(ThrottledAlone));
        match once.send().await {
            Err(error) if error.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) && is_made(self, name, owner).await? => Ok(Submission::new(name, None)),
            Err(error) if error.as_service_error().is_some_and(|refused| refused.is_bucket_already_owned_by_you() || refused.is_bucket_already_exists()) => Err(self.read_error(CREATE)(error)),
            answer => answer.map(|_| Submission::new(name, None)).map_err(self.write_error(CREATE)),
        }
    }

    fn marks(&self) -> bool { self.provider == Provider::Aws }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.at(&found.location).tag(&found.identity.id, &[(Owner::KEY, Some(owner.to_string()))]).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let storage = self.at(&found.location);
        for change in found.observed.required(&found.identity.id, *spec, self.provider)? {
            storage.change_bucket(&found.identity.id, &change).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        const DELETE: &str = "delete the bucket";
        match self.at(&found.location).s3.delete_bucket().bucket(&found.identity.id).send().await {
            Err(error) if has_code(&error, "NoSuchBucket") => Ok(None),
            Err(error) if has_code(&error, "BucketNotEmpty") => Err(self.read_error(DELETE)(error)),
            answer => answer.map(|_| None).map_err(self.write_error(DELETE)),
        }
    }
}

async fn is_made(supplier: &dyn Supplier<Bucket>, name: &str, owner: Uuid) -> Result<bool, ProviderError> {
    match supplier.find(Lookup::Id(name)).await? {
        Some(found) if !found.is_owned_by(owner) => Err(supplier.provider().refuse(name, Refusal::State("the account already has a bucket with the name"))),
        found => Ok(found.is_some()),
    }
}

fn known<T>(setting: &Result<T, ProviderError>, is_needed: bool) -> Result<Option<&T>, Refusal> {
    match setting {
        Ok(held) => Ok(Some(held)),
        Err(_) if !is_needed => Ok(None),
        Err(error) if is_unsupported(error) => Err(Refusal::Unsupported("the store has no such setting")),
        Err(_) => Err(Refusal::State("a setting of the bucket was not read")),
    }
}

fn is_lacking<T>(setting: &Result<T, ProviderError>) -> bool { setting.as_ref().is_err_and(is_unsupported) }
