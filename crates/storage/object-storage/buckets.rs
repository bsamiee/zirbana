use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::create_bucket::CreateBucketError;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::operation::head_bucket::HeadBucketError;
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CorsRule, CreateBucketConfiguration, DefaultRetention, ObjectLockConfiguration, ObjectLockRetentionMode, ObjectOwnership,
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
use zirbana_accounts::{Discovery, Identity, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Standing, Submission, Supplier, present};

use self::access::{Access, CONTESTED, is_open, public_policies, public_read};
use self::cors::allowing;
use self::lifecycle::{RELEASED_DAYS, expiration_days, expiring, is_released};
use self::retention::{default_retention, is_enabled, pairs};
use crate::client::{ObjectStorage, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod backblaze;
pub mod cloudflare;
pub mod cors;
pub mod lifecycle;
mod retention;

pub use self::retention::Retained;

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BucketSpec {
    pub public: bool,
    pub versioned: Option<bool>,
    pub expiration_days: Option<NonZero<u32>>,
    pub append_only: bool,
    pub origins: BTreeSet<String>,
}

impl BucketSpec {
    fn retention_days(&self, provider: Provider) -> Option<u32> {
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
    AllowOrigins(BTreeSet<String>),
}

#[derive(Debug, Default)]
pub struct Bucket {
    pub access: Result<Access, ProviderError> = Ok(Access::Policy(None)),
    pub public_access_block: Result<Option<PublicAccessBlockConfiguration>, ProviderError> = Ok(None),
    pub versioning: Result<Option<BucketVersioningStatus>, ProviderError> = Ok(None),
    pub lifecycle: Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> = Ok(None),
    pub cors: Result<Vec<CorsRule>, ProviderError> = Ok(Vec::new()),
    pub object_lock: Result<Option<ObjectLockConfiguration>, ProviderError> = Ok(None),
    pub retained: Result<Retained, ProviderError> = Ok(Retained { .. }),
    pub encryption: Result<BTreeSet<String>, ProviderError> = Ok(BTreeSet::new()),
}

impl Resource for Bucket {
    type Change<'input> = BucketSpec;
    type Request<'input> = (&'input str, &'input BucketSpec);

    fn compare(found: &Observation<Self>, change: &BucketSpec, provider: Provider) -> Standing {
        match found.observed.changes(&found.identity.id, Some(change), provider) {
            Ok(changes) if changes.is_empty() => Standing::Settled,
            Ok(_) => Standing::Differs,
            Err(errors) => Standing::Refused(errors.first().refusal().unwrap_or(Refusal::Invalid("the store cannot represent the settings"))),
        }
    }
}

impl Bucket {
    pub fn changes(&self, name: &str, spec: Option<&BucketSpec>, provider: Provider) -> Result<Vec<BucketChange>, NEVec<ProviderError>> {
        let settings = Validated::from(self.setting_changes(name, spec, provider));
        Validated::from(self.access_change(name, spec, provider)).map2(settings, |access, settings| iter::chain(access, settings).collect()).ok()
    }

    fn access_change(&self, name: &str, spec: Option<&BucketSpec>, provider: Provider) -> Result<Option<BucketChange>, ProviderError> {
        let refused = |refusal: Refusal| provider.refuse(name, refusal);
        let public = spec.is_some_and(|spec| spec.public);
        let is_changed = match known(&self.access, spec.is_some() && (public || !is_lacking(&self.access))).map_err(refused)? {
            Some(Access::Switch(is_public)) => Ok(*is_public != public),
            Some(Access::Served(domain)) if spec.is_some() && !public =>
                Err(provider.refuse(format_args!("{name} at {domain}"), Refusal::State("the custom domain serves it to everyone. Disable the domain first"))),
            None | Some(Access::Served(_)) => Ok(false),
            Some(Access::Policy(policy)) => {
                let block = known(&self.public_access_block, public && !is_lacking(&self.public_access_block)).map_err(refused)?.and_then(Option::as_ref);
                let merged = public_read(policy.as_ref(), name, public, provider)?;
                let is_contested = spec.is_some() && !public && is_open(merged.as_ref().or(policy.as_ref()));
                (!is_contested).ok_or_else(|| refused(Refusal::State(CONTESTED))).map(|()| merged.is_some() || public && public_policies(block, false).is_some())
            }
        };
        Ok(is_changed?.then_some(BucketChange::SetPublic(public)))
    }

    fn setting_changes(&self, name: &str, spec: Option<&BucketSpec>, provider: Provider) -> Result<Vec<BucketChange>, ProviderError> {
        let refused = |refusal: Refusal| provider.refuse(name, refusal);
        let BucketSpec { versioned, expiration_days: days, append_only, origins, .. } = spec.cloned().unwrap_or_default();
        let retention = spec.map(|spec| spec.retention_days(provider));
        let lock = known(&self.object_lock, append_only).map_err(refused)?;
        let retained = known(&self.retained, append_only).map_err(refused)?;
        let is_locked = lock.is_some_and(|lock| is_enabled(lock.as_ref()));
        let status = known(&self.versioning, versioned.is_some() || append_only && !is_locked && !is_lacking(&self.versioning)).map_err(refused)?;
        let lifecycle = known(&self.lifecycle, days.is_some()).map_err(refused)?.map(Option::as_ref);
        let cors = known(&self.cors, !origins.is_empty()).map_err(refused)?;

        let wanted = match append_only.then_some(true).or(versioned) {
            None => Ok(None),
            Some(true) => Ok(Some(BucketVersioningStatus::Enabled)),
            Some(false) if provider == Provider::Backblaze => Err(refused(Refusal::Unsupported("the store keeps the versions of every bucket"))),
            Some(false) if is_locked => Err(refused(Refusal::State("its object lock keeps every version"))),
            Some(false) => Ok(status.and_then(Option::as_ref).map(|_| BucketVersioningStatus::Suspended)),
        }?;
        let has_versions = status.map_or_else(|| !is_lacking(&self.versioning), |held| held.is_some() || wanted.is_some());
        let switched = wanted.filter(|wanted| status.is_some_and(|held| held.as_ref() != Some(wanted))).map(BucketChange::PutVersioning);

        let was_locked = retained.is_some_and(|retained| retained.default_days.is_some()) || lifecycle.flatten().is_some_and(is_released);
        let is_unlocked = retention == Some(None) && versioned.is_none() && was_locked;
        let replaced_days = is_unlocked.then_some(RELEASED_DAYS).or(days).filter(|_| has_versions);
        let merged = lifecycle.map(|held| expiring(held, days, replaced_days, provider)).transpose()?.flatten();
        let expired = merged.map(|_| BucketChange::Expire { days, replaced_days });
        let answered = cors.map(|held| allowing(held, &origins, provider)).transpose()?.flatten();
        let allowed = answered.map(|_| BucketChange::AllowOrigins(origins));

        let protection = lock.zip(retained).zip(retention).map(|((lock, retained), retention_days)| {
            let restated = retained.restated(lock.as_ref(), retention_days).map(|(_, next)| next);
            let held_days = restated.unwrap_or(*retained).days;
            let locked = restated.map(|_| BucketChange::PutObjectLock { retention_days });
            [locked, retention_days.filter(|longer| held_days < Some(*longer)).map(|longer| BucketChange::RetainVersions { days: longer })]
        });
        Ok([switched, expired, allowed].into_iter().chain(protection.into_iter().flatten()).flatten().collect())
    }

    fn required(&self, name: &str, spec: &BucketSpec, provider: Provider) -> Result<Vec<BucketChange>, ProviderError> {
        self.changes(name, Some(spec), provider).map_err(|refused| refused.into_nonempty_iter().next().0)
    }

    #[must_use]
    pub fn is_public(&self) -> Option<bool> {
        let is_restricted = self.public_access_block.as_ref().ok().and_then(Option::as_ref).is_some_and(|block| block.restrict_public_buckets == Some(true));
        self.access.as_ref().ok().map(|access| access.is_public() && !is_restricted)
    }

    #[must_use]
    pub fn expiration_days(&self) -> BTreeSet<u32> { self.expirations().0 }

    #[must_use]
    pub fn origins(&self) -> BTreeSet<&str> { self.cors.iter().flatten().flat_map(CorsRule::allowed_origins).map(String::as_str).collect() }

    pub fn unresolved(&self) -> impl Iterator<Item = String> {
        let Self { access, public_access_block: block, versioning, lifecycle, cors, object_lock: lock, retained, encryption } = self;
        let access = [access.as_ref().err(), block.as_ref().err()];
        let failures = [versioning.as_ref().err(), lifecycle.as_ref().err(), cors.as_ref().err(), lock.as_ref().err(), retained.as_ref().err(), encryption.as_ref().err()];
        let unread = access.into_iter().chain(failures).flatten().filter(|error| !is_unsupported(error)).map(|error| Report::new(error).to_string());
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
        let origins = self.origins();
        (!origins.is_empty()).then(|| write!(line, ", answers pages of [{}]", origins.iter().format(", "))).transpose()?;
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
            let held = block.clone().unwrap_or_else(|| PublicAccessBlockConfiguration::builder().build());
            let [acls, ignored, policy, restricted] = [held.block_public_acls, held.ignore_public_acls, held.block_public_policy, held.restrict_public_buckets].map(Option::unwrap_or_default);
            json!({ "blockPublicAcls": acls, "ignorePublicAcls": ignored, "blockPublicPolicy": policy, "restrictPublicBuckets": restricted })
        });
        json!({
            "versioning": self.version_status(), "public": self.is_public(), "expirationDays": self.expiration_days(), "origins": self.origins(),
            "objectLock": lock, "publicAccessBlock": block, "encryption": self.encryption.as_ref().ok(), "unresolved": self.unresolved().collect::<Vec<_>>()
        })
        .serialize(serializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn bucket_names(&self) -> Result<BTreeSet<String>, ProviderError> { Ok(self.listed(None).await?.into_iter().filter_map(|bucket| bucket.name).collect()) }

    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let settings = futures::future::join4(self.policy(name), self.public_access_block(name), self.versioning(name), self.lifecycle(name));
        let marks = futures::future::join4(self.cors(name), self.object_lock(name), self.tags(name), self.encryption(name));
        let (holding, (policy, public_access_block, versioning, lifecycle), (cors, object_lock, tags, encryption)) = Box::pin(futures::future::join3(self.holding(name), settings, marks)).await;
        let Some(storage) = holding? else { return Ok(None) };
        if storage.s3.config().region() != self.s3.config().region() {
            return Box::pin(storage.bucket(name)).await;
        }
        let owner = tags.as_ref().ok().and_then(|tags| Owner::among(pairs(tags)));
        let retained = tags.and_then(|tags| Retained::read(self.provider, pairs(&tags)));
        let observed = Bucket { access: policy.map(Access::Policy), public_access_block, versioning, lifecycle, cors, object_lock, retained, encryption };
        Ok(Some(Observation { name: Some(name.to_owned()), location: storage.location, ..Observation::new(name, name, owner, true, observed) }))
    }

    pub async fn delete_bucket(&self, name: &str) -> Result<(), ProviderError> {
        const DELETE: &str = "delete the bucket";
        match self.s3.delete_bucket().bucket(name).send().await {
            Err(error) if error.code() == Some("NoSuchBucket") => Ok(()),
            Err(error) if error.code() == Some("BucketNotEmpty") => Err(self.read_error(DELETE)(error)),
            answer => answer.map(drop).map_err(self.write_error(DELETE)),
        }
    }

    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        const VERSIONING: &str = "write the bucket's versioning";
        match change {
            BucketChange::SetPublic(public) => self.set_public(name, *public).await,
            BucketChange::PutVersioning(status) => {
                let request = self.s3.put_bucket_versioning().bucket(name).versioning_configuration(VersioningConfiguration::builder().status(status.clone()).build());
                match request.send().await {
                    Err(error) if error.code() == Some("InvalidBucketState") => Err(self.read_error(VERSIONING)(error)),
                    answer => answer.map(drop).map_err(self.write_error(VERSIONING)),
                }
            }
            BucketChange::PutObjectLock { retention_days } => self.set_default_retention(name, *retention_days).await,
            BucketChange::RetainVersions { days } => {
                let record = async |held: Retained| {
                    let [_, retained_days, uploads_until] = held.marks();
                    self.tag(name, &[retained_days, uploads_until]).await
                };
                self.retain_versions(name, *days, self.retained(name).await?, record).await
            }
            BucketChange::Expire { days, replaced_days } => self.expire(name, *days, *replaced_days).await,
            BucketChange::AllowOrigins(origins) => self.allow_origins(name, origins).await,
        }
    }

    async fn holding(&self, name: &str) -> Result<Option<Self>, ProviderError> {
        const FIND: &str = "find the bucket, which answers alike when it is missing and when it is denied";
        match self.s3.head_bucket().bucket(name).send().await {
            Ok(head) => Ok(Some(Self { location: Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None }, ..self.clone() })),
            Err(error) if error.as_service_error().is_some_and(HeadBucketError::is_not_found) => Ok(None),
            Err(error) if let Some(region) = self.elsewhere(&error) => Ok(Some(self.at(&Location { region: Some(region), zone: None }))),
            Err(error) => Err(ProviderError::unread(name)(self.read_error(FIND)(error))),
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
        let held = present(self.s3.get_bucket_encryption().bucket(name).send().await.map_err(self.read_error("read the bucket's encryption")))?;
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

    async fn recover(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        const CREATE: &str = "create the bucket";
        if self.holding(name).await?.is_some() && is_made(self, name, owner).await? {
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
        let (name, storage) = (&found.identity.id, self.at(&found.location));
        in_turn(&found.observed.required(name, spec, self.provider)?, |change| storage.change_bucket(name, change)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.at(&found.location).delete_bucket(&found.identity.id).await.map(|()| None) }
}

async fn in_turn<'change, Running>(changes: &'change [BucketChange], run: impl Fn(&'change BucketChange) -> Running) -> Result<(), ProviderError>
where Running: Future<Output = Result<(), ProviderError>> {
    for (index, change) in changes.iter().enumerate() {
        run(change).await.map_err(|error| if index == 0 { error } else { error.unconfirmed() })?;
    }
    Ok(())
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
