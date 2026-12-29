use core::{fmt, iter, num::NonZero};
use std::{collections::BTreeSet, error::Report};

use async_trait::async_trait;
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CorsRule, CreateBucketConfiguration, DefaultRetention, LifecycleRule, ObjectLockRetentionMode, ObjectOwnership,
    PublicAccessBlockConfiguration, Tag, VersioningConfiguration,
};
use aws_sdk_s3::{config::Builder, operation::create_bucket::CreateBucketError, operation::head_bucket::HeadBucketError};
use futures::{StreamExt, TryStreamExt, future, stream};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;
use validated::Validated;
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{
    Comparison, Difference, Discovery, Identity, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, present,
};

use self::access::{Access, CONTESTED, allows_anonymous, merge_public_access_block, merge_public_read};
use self::cors::merge_browser_rule;
use self::lifecycle::{RELEASED_DAYS, expiration_days, is_released, merge_expiration_rule};
use self::retention::pairs;
use crate::objects::ObjectProperty;
use crate::s3::{ObjectStorage, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod backblaze;
pub mod cloudflare;
pub mod cors;
pub mod lifecycle;
mod retention;

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 8;

const UNREPRESENTABLE: Refusal = Refusal::Invalid("the store cannot represent the settings");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub versioning: Versioning = Versioning::Optional,
    pub object_lock: bool = true,
    pub longest_retention_days: u32 = 36_500,
    pub conditional_writes: Enforcement = Enforcement::Requested,
    pub conditional_deletes: Enforcement = Enforcement::Requested,
    pub missing_properties: &'static [ObjectProperty] = &[],
}

impl Capabilities {
    #[must_use]
    pub const fn keeps_versions(self) -> bool { !matches!(self.versioning, Versioning::Never) }

    #[must_use]
    pub fn keeps(self, property: ObjectProperty) -> bool {
        let has_history = match property {
            ObjectProperty::VersionId => self.keeps_versions(),
            ObjectProperty::Retention | ObjectProperty::LegalHold => self.object_lock,
            ObjectProperty::ContentType
            | ObjectProperty::ContentEncoding
            | ObjectProperty::ContentDisposition
            | ObjectProperty::ContentLanguage
            | ObjectProperty::CacheControl
            | ObjectProperty::Expires
            | ObjectProperty::WebsiteRedirect
            | ObjectProperty::UserMetadata
            | ObjectProperty::Tags
            | ObjectProperty::LastModified
            | ObjectProperty::EventHold => true,
        };
        has_history && !self.missing_properties.contains(&property)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, strum::Display)]
#[serde(rename_all = "camelCase")]
pub enum Enforcement {
    #[strum(to_string = "supported by the selected store")]
    Supported,
    #[strum(to_string = "requested, server enforcement unconfirmed")]
    Requested,
    #[strum(to_string = "unsupported, restore blocked")]
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versioning {
    Never,
    Optional,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Expected,
    Another,
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BucketSpec {
    pub public: bool,
    pub versioned: Option<bool>,
    pub expiration_days: Option<NonZero<u32>>,
    pub append_only: bool,
    pub origins: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketChange {
    SetPublic(bool),
    PutVersioning(BucketVersioningStatus),
    PutObjectLock { retention_days: Option<u32> },
    RetainVersions { days: u32 },
    Expire { days: Option<NonZero<i32>>, replaced_days: Option<NonZero<i32>> },
    AllowOrigins(BTreeSet<String>),
}

#[derive(Debug, Default, schemars::JsonSchema)]
#[schemars(with = "Description<'static>")]
pub struct Bucket {
    pub access: Result<Access, ProviderError> = Ok(Access::Policy(None)),
    pub public_access_block: Result<Option<PublicAccessBlockConfiguration>, ProviderError> = Ok(None),
    pub versioning: Result<Option<BucketVersioningStatus>, ProviderError> = Ok(None),
    pub lifecycle: Result<Vec<LifecycleRule>, ProviderError> = Ok(Vec::new()),
    pub cors: Result<Vec<CorsRule>, ProviderError> = Ok(Vec::new()),
    pub object_lock: Result<Option<ObjectLock>, ProviderError> = Ok(None),
    pub retention: Result<RetentionState, ProviderError> = Ok(RetentionState { .. }),
    pub encryption: Result<BTreeSet<String>, ProviderError> = Ok(BTreeSet::new()),
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Description<'bucket> {
    versioning: Option<&'bucket str>,
    public: Option<bool>,
    expiration_days: Option<BTreeSet<u32>>,
    origins: Option<BTreeSet<&'bucket str>>,
    object_lock: Option<Lock<'bucket>>,
    public_access_block: Option<PublicAccess>,
    encryption: Option<&'bucket BTreeSet<String>>,
    unresolved: Vec<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Lock<'bucket> {
    enabled: bool,
    mode: Option<&'bucket str>,
    days: Option<i32>,
    years: Option<i32>,
}

#[derive(Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct PublicAccess {
    #[serde(flatten)]
    acls: AclBlock,
    block_public_policy: bool,
    restrict_public_buckets: bool,
}

#[derive(Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AclBlock {
    block_public_acls: bool,
    ignore_public_acls: bool,
}

impl Resource for Bucket {
    type Change<'input> = BucketSpec;
    type Request<'input> = (&'input str, &'input BucketSpec);
    type Capabilities = Capabilities;

    fn compare(found: &Observation<Self>, change: &BucketSpec, provider: Provider, capabilities: Capabilities) -> Comparison {
        match found.observed.changes(&found.identity.id, Some(change), provider, capabilities) {
            Ok(changes) => Comparison { differences: changes.iter().map(|needed| found.observed.difference(needed)).collect(), ..Comparison::default() },
            Err(errors) => Comparison { refusal: Some(errors.first().refusal().unwrap_or(UNREPRESENTABLE)), ..Comparison::default() },
        }
    }
}

impl Bucket {
    fn difference(&self, change: &BucketChange) -> Difference {
        let retention = self.retention.as_ref().ok();
        match change {
            BucketChange::SetPublic(public) => Difference::new("public", public, self.is_public()),
            BucketChange::PutVersioning(status) => Difference::new("versioning", status.as_str(), self.version_status()),
            BucketChange::PutObjectLock { retention_days } => Difference::new("objectLock", retention_days, retention.and_then(|held| held.default_days)),
            BucketChange::RetainVersions { days } => Difference::new("retainedDays", days, retention.and_then(|held| held.version_days)),
            BucketChange::Expire { days, .. } => Difference::new("expirationDays", days, self.expiration_days()),
            BucketChange::AllowOrigins(origins) => Difference::new("origins", origins, self.origins()),
        }
    }

    pub fn changes(&self, name: &str, spec: Option<&BucketSpec>, provider: Provider, capabilities: Capabilities) -> Result<Vec<BucketChange>, NEVec<ProviderError>> {
        let access = self.access_change(name, spec).map_err(|refusal| match &self.access {
            Ok(Access::Served(domain)) => provider.refuse(format_args!("{name} at {domain}"), refusal),
            _ => provider.refuse(name, refusal),
        });
        let days = spec.and_then(|spec| spec.expiration_days).map(|days| {
            let beyond = |_| format!("{name} cannot expire its objects after {days} days, as a store counts at most {} days", i32::MAX);
            NonZero::<i32>::try_from(days).map_err(beyond).map_err(ProviderError::sdk(provider, "write the bucket's lifecycle rules"))
        });
        let settings = days.transpose().and_then(|days| self.setting_changes(spec, days, capabilities).map_err(|refusal| provider.refuse(name, refusal)));
        Validated::from(access).map2(settings.into(), |access, settings| iter::chain(access, settings).collect()).ok()
    }

    fn access_change(&self, name: &str, spec: Option<&BucketSpec>) -> Result<Option<BucketChange>, Refusal> {
        let public = spec.is_some_and(|spec| spec.public);
        let is_changed = match readable(&self.access, spec.is_some() && (public || !is_unsupported_setting(&self.access)))? {
            Some(Access::Switch(is_public)) => *is_public != public,
            Some(Access::Served(_)) if spec.is_some() && !public => return Err(Refusal::State("the custom domain serves it to everyone. Disable the domain first")),
            None | Some(Access::Served(_)) => false,
            Some(Access::Policy(policy)) => {
                let block = readable(&self.public_access_block, public && !is_unsupported_setting(&self.public_access_block))?.and_then(Option::as_ref);
                let merged = merge_public_read(policy.as_ref(), name, public)?;
                let is_contested = spec.is_some() && !public && allows_anonymous(merged.as_ref().or(policy.as_ref()));
                (!is_contested).ok_or(CONTESTED)?;
                merged.is_some() || public && merge_public_access_block(block, false).is_some()
            }
        };
        Ok(is_changed.then_some(BucketChange::SetPublic(public)))
    }

    fn setting_changes(&self, spec: Option<&BucketSpec>, days: Option<NonZero<i32>>, capabilities: Capabilities) -> Result<Vec<BucketChange>, Refusal> {
        let settings = BucketSpec::default();
        let BucketSpec { versioned, append_only, origins, .. } = spec.unwrap_or(&settings);
        let (versioned, append_only) = (*versioned, *append_only);
        (!append_only || capabilities.object_lock).ok_or(Refusal::Unsupported("it cannot lock an object version"))?;
        (versioned.is_none() || capabilities.keeps_versions()).ok_or(Refusal::Unsupported("it keeps one version of each object"))?;
        let longest = capabilities.longest_retention_days;
        let retention_days = append_only.then(|| days.map_or(longest, |days| days.get().cast_unsigned().min(longest)));
        let lock = readable(&self.object_lock, append_only)?;
        let retention = readable(&self.retention, append_only)?;
        let is_locked = matches!(lock, Some(Some(_)));
        let status = readable(&self.versioning, versioned.is_some() || append_only && !is_locked && !is_unsupported_setting(&self.versioning))?;
        let lifecycle = readable(&self.lifecycle, days.is_some())?;
        let cors = readable(&self.cors, !origins.is_empty())?;

        let wanted = match append_only.then_some(true).or(versioned) {
            None => None,
            Some(true) => Some(BucketVersioningStatus::Enabled),
            Some(false) if capabilities.versioning == Versioning::Always => return Err(Refusal::Unsupported("the store keeps the versions of every bucket")),
            Some(false) if is_locked => return Err(Refusal::State("its object lock keeps every version")),
            Some(false) => status.and_then(Option::as_ref).map(|_| BucketVersioningStatus::Suspended),
        };
        let has_versions = status.map_or_else(|| !is_unsupported_setting(&self.versioning), |held| held.is_some() || wanted.is_some());
        let switched = wanted.filter(|wanted| status.is_some_and(|held| held.as_ref() != Some(wanted))).map(BucketChange::PutVersioning);

        let was_locked = retention.is_some_and(|retention| retention.default_days.is_some()) || lifecycle.is_some_and(|rules| is_released(rules));
        let is_unlocked = spec.is_some() && !append_only && versioned.is_none() && was_locked;
        let replaced_days = is_unlocked.then_some(RELEASED_DAYS).or(days).filter(|_| has_versions);
        let expired = lifecycle.map(|held| merge_expiration_rule(held, days, replaced_days)).transpose()?.flatten().map(|_| BucketChange::Expire { days, replaced_days });
        let allowed = cors.map(|held| merge_browser_rule(held, origins)).transpose()?.flatten().map(|_| BucketChange::AllowOrigins(origins.clone()));

        let protection = lock.zip(retention).filter(|_| spec.is_some()).map(|(lock, retention)| {
            let restated = retention.default_retention_update(lock.as_ref(), retention_days).map(|(_, next)| next);
            let held_days = restated.unwrap_or(*retention).version_days;
            let locked = restated.map(|_| BucketChange::PutObjectLock { retention_days });
            [locked, retention_days.filter(|longer| held_days < Some(*longer)).map(|longer| BucketChange::RetainVersions { days: longer })]
        });
        Ok([switched, expired, allowed].into_iter().chain(protection.into_iter().flatten()).flatten().collect())
    }

    fn required(&self, name: &str, spec: &BucketSpec, provider: Provider, capabilities: Capabilities) -> Result<Vec<BucketChange>, ProviderError> {
        self.changes(name, Some(spec), provider, capabilities).map_err(|refused| refused.into_nonempty_iter().next().0)
    }

    #[must_use]
    pub fn is_public(&self) -> Option<bool> {
        let access = self.access.as_ref().ok()?;
        match &self.public_access_block {
            Err(error) if matches!(access, Access::Policy(_)) && access.is_public() && !is_unsupported(error) => None,
            Ok(Some(block)) if block.restrict_public_buckets == Some(true) => Some(false),
            _ => Some(access.is_public()),
        }
    }

    #[must_use]
    pub fn expiration_days(&self) -> BTreeSet<u32> { self.expirations().0 }

    #[must_use]
    pub fn origins(&self) -> BTreeSet<&str> { self.cors.iter().flatten().flat_map(CorsRule::allowed_origins).map(String::as_str).collect() }

    pub fn unresolved(&self) -> impl Iterator<Item = String> {
        let Self { access, public_access_block: block, versioning, lifecycle, cors, object_lock: lock, retention, encryption } = self;
        let failures = [
            access.as_ref().err(),
            block.as_ref().err(),
            versioning.as_ref().err(),
            lifecycle.as_ref().err(),
            cors.as_ref().err(),
            lock.as_ref().err(),
            retention.as_ref().err(),
            encryption.as_ref().err(),
        ];
        let unread = failures.into_iter().flatten().filter(|error| !is_unsupported(error)).map(|error| Report::new(error).to_string());
        unread.chain(self.expirations().1.into_iter().map(str::to_owned))
    }

    fn expirations(&self) -> (BTreeSet<u32>, BTreeSet<&'static str>) { self.lifecycle.as_deref().ok().map_or_default(expiration_days) }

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
        self.object_lock.iter().try_for_each(|lock| write!(line, ", object lock {}", lock.is_some()))?;
        self.unresolved().try_for_each(|note| write!(line, "\n  unresolved: {note}"))
    }
}

impl Serialize for Bucket {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        let object_lock = self.object_lock.as_ref().ok().map(|lock| {
            let held = lock.as_ref().and_then(|lock| lock.default_retention.as_ref());
            let mode = held.and_then(DefaultRetention::mode).map(ObjectLockRetentionMode::as_str);
            Lock { enabled: lock.is_some(), mode, days: held.and_then(DefaultRetention::days), years: held.and_then(DefaultRetention::years) }
        });
        let public_access_block = self.public_access_block.as_ref().ok().map(|block| {
            block.as_ref().map_or_default(|held| PublicAccess {
                acls: AclBlock { block_public_acls: held.block_public_acls.unwrap_or_default(), ignore_public_acls: held.ignore_public_acls.unwrap_or_default() },
                block_public_policy: held.block_public_policy.unwrap_or_default(),
                restrict_public_buckets: held.restrict_public_buckets.unwrap_or_default(),
            })
        });
        Description {
            versioning: self.version_status(),
            public: self.is_public(),
            expiration_days: self.lifecycle.as_ref().ok().map(|_| self.expiration_days()),
            origins: self.cors.as_ref().ok().map(|_| self.origins()),
            object_lock,
            public_access_block,
            encryption: self.encryption.as_ref().ok(),
            unresolved: self.unresolved().collect(),
        }
        .serialize(serializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn bucket_names(&self) -> Result<BTreeSet<String>, ProviderError> {
        self.list_buckets(None).await?.into_iter().map(|bucket| bucket.name.filter(|name| !name.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider, "a listed bucket"))).collect()
    }

    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let settings = future::join4(self.policy(name), self.public_access_block(name), self.versioning(name), self.lifecycle(name));
        let marks = future::join4(self.cors(name), self.object_lock(name), self.tags(name), self.encryption(name));
        let (located, (policy, public_access_block, versioning, lifecycle), (cors, object_lock, tags, encryption)) = Box::pin(future::join3(self.locate_bucket(name), settings, marks)).await;
        let Some(storage) = located? else { return Ok(None) };
        if storage.s3.config().region() != self.s3.config().region() {
            return Box::pin(storage.bucket(name)).await;
        }
        let owner = tags.as_ref().ok().and_then(|tags| Owner::among(pairs(tags)));
        let retention = tags.and_then(|tags| RetentionState::from_metadata(self.provider, pairs(&tags)));
        let observed = Bucket { access: policy.map(Access::Policy), public_access_block, versioning, lifecycle: lifecycle.map(|(rules, _)| rules), cors, object_lock, retention, encryption };
        Ok(Some(Observation { name: Some(name.to_owned()), location: storage.location, ..Observation::new(name, name, owner, true, observed) }))
    }

    pub async fn holder(&self, name: &str, account: &str) -> Result<Holder, ProviderError> {
        match (&self.account, self.provider) {
            (Some(held), _) => Ok(if held == account { Holder::Expected } else { Holder::Another }),
            (None, Provider::Aws) => {
                let is_denied = |error: &ProviderError| error.status() == Some(StatusCode::FORBIDDEN);
                let located = match self.locate_bucket(name).await {
                    Err(error) if is_denied(&error) => return Ok(Holder::Unknown),
                    located => located?.ok_or_else(|| self.provider.refuse(name, Refusal::Absent))?,
                };
                let owned = located.s3.head_bucket().bucket(name).expected_bucket_owner(account).send().await;
                match owned.map_err(self.read_error("compare the account of the bucket")) {
                    Err(error) if is_denied(&error) => Ok(Holder::Another),
                    owned => owned.map(|_| Holder::Expected),
                }
            }
            (None, _) => Ok(Holder::Unknown),
        }
    }

    pub async fn delete_bucket(&self, name: &str) -> Result<(), ProviderError> { present(self.write("delete the bucket", self.s3.delete_bucket().bucket(name).send()).await).map(drop) }

    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(public) => self.set_public(name, *public).await,
            BucketChange::PutVersioning(status) => {
                let versioning = VersioningConfiguration::builder().status(status.clone()).build();
                self.write("write the bucket's versioning", self.s3.put_bucket_versioning().bucket(name).versioning_configuration(versioning).send()).await
            }
            BucketChange::PutObjectLock { retention_days } => self.set_default_retention(name, *retention_days).await,
            BucketChange::RetainVersions { days } => {
                let (retained, outcome) = self.retain_versions(name, *days, self.retention(name).await?).await?;
                let [_, recorded @ ..] = retained.metadata();
                self.tag(name, &recorded).await?;
                outcome
            }
            BucketChange::Expire { days, replaced_days } => self.expire(name, *days, *replaced_days).await,
            BucketChange::AllowOrigins(origins) => self.allow_origins(name, origins).await,
        }
    }

    async fn locate_bucket(&self, name: &str) -> Result<Option<Self>, ProviderError> {
        const FIND: &str = "find the bucket, which answers alike when it is missing and when it is denied";
        match self.s3.head_bucket().bucket(name).send().await {
            Ok(head) => Ok(Some(Self { location: Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None }, ..self.clone() })),
            Err(error) if error.as_service_error().is_some_and(HeadBucketError::is_not_found) => Ok(None),
            Err(error)
                if let Some(region) = error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).map(str::to_owned)
                    && self.s3.config().region().is_none_or(|held| held.as_ref() != region.as_str()) =>
                Ok(Some(self.at(Some(&region)))),
            Err(error) => Err(ProviderError::unread(name)(self.read_error(FIND)(error))),
        }
    }

    pub(crate) async fn versioning(&self, name: &str) -> Result<Option<BucketVersioningStatus>, ProviderError> {
        self.s3.get_bucket_versioning().bucket(name).send().await.map(|answer| answer.status).map_err(self.read_error("read the bucket's versioning"))
    }

    async fn encryption(&self, name: &str) -> Result<BTreeSet<String>, ProviderError> {
        let held = self.read("read the bucket's encryption", self.s3.get_bucket_encryption().bucket(name).send()).await?;
        let rules = held.and_then(|held| held.server_side_encryption_configuration).into_iter().flat_map(|configuration| configuration.rules);
        Ok(rules.filter_map(|rule| Some(rule.apply_server_side_encryption_by_default?.sse_algorithm.as_str().to_owned())).collect())
    }

    async fn list_buckets(&self, prefix: Option<&str>) -> Result<Vec<types::Bucket>, ProviderError> {
        const PAGE: i32 = 10_000;
        let region = self.location.region.clone().filter(|_| self.provider == Provider::Aws);
        let pages = self.s3.list_buckets().set_prefix(prefix.map(str::to_owned)).set_bucket_region(region).into_paginator().page_size(PAGE).items().send();
        pages.try_collect().await.map_err(self.read_error("list the buckets of the account"))
    }

    async fn read_listed(&self, native: types::Bucket) -> Result<Option<Observation<Bucket>>, ProviderError> {
        self.at(native.bucket_region()).bucket(native.name().unwrap_or_default()).await.map(|found| found.map(|found| self.with_listed_identity(&native, found)))
    }

    fn with_listed_identity(&self, native: &types::Bucket, found: Observation<Bucket>) -> Observation<Bucket> {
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
    fn capabilities(&self) -> Capabilities { self.capabilities }

    fn list(&self) -> Discovery<'_, Bucket> {
        let buckets = stream::once(self.list_buckets(None)).map_ok(|buckets| stream::iter(buckets).map(|native| self.read_listed(native)).buffered(CONCURRENT_READS));
        buckets.try_flatten().try_filter_map(async |found| Ok(found)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match (lookup, self.provider) {
            (Lookup::Owner(_), _) => lookup.select(self.provider, self.list()).await,
            (Lookup::Id(name), Provider::Aws) => self.bucket(name).await,
            (Lookup::Id(name), _) => {
                let (listed, found) = future::join(self.list_buckets(Some(name)), self.bucket(name)).await;
                match listed?.iter().find(|native| native.name() == Some(name)) {
                    Some(native) => Ok(found?.map(|found| self.with_listed_identity(native, found))),
                    None => Ok(None),
                }
            }
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        const CREATE: &str = "create the bucket";
        (spec.versioned.is_none() || self.capabilities.keeps_versions()).ok_or_else(|| self.provider.refuse(name, Refusal::Unsupported("it keeps no object versions")))?;
        (!spec.append_only || self.capabilities.object_lock).ok_or_else(|| self.provider.refuse(name, Refusal::Unsupported("it cannot lock an object version")))?;
        if self.locate_bucket(name).await?.is_some() && has_owned_bucket(self, name, owner).await? {
            return Ok(Submission::new(name, None));
        }
        let is_marked = self.marks();
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(ProviderError::sdk(self.provider, CREATE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, "auto" | "us-east-1"));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration).set_object_lock_enabled_for_bucket(spec.append_only.then_some(true));
        let once = request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).customize().config_override(Builder::new().retry_classifier(SafeMutationRetries));
        match once.send().await {
            Err(error) if error.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, None)),
            answer => answer.map(|_| Submission::new(name, None)).map_err(self.write_error(CREATE)),
        }
    }

    fn marks(&self) -> bool { self.provider == Provider::Aws }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.at(found.location.region.as_deref()).tag(&found.identity.id, &[(Owner::KEY, Some(owner.to_string()))]).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, storage) = (&found.identity.id, self.at(found.location.region.as_deref()));
        apply_in_order(&found.observed.required(name, spec, self.provider, self.capabilities)?, |change| storage.change_bucket(name, change)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.at(found.location.region.as_deref()).delete_bucket(&found.identity.id).await.map(|()| None)
    }
}

async fn apply_in_order<'change, Running>(changes: &'change [BucketChange], run: impl Fn(&'change BucketChange) -> Running) -> Result<(), ProviderError>
where Running: Future<Output = Result<(), ProviderError>> {
    for (index, change) in changes.iter().enumerate() {
        run(change).await.map_err(|error| if index == 0 { error } else { error.unconfirmed() })?;
    }
    Ok(())
}

async fn has_owned_bucket(supplier: &dyn Supplier<Bucket>, name: &str, owner: Uuid) -> Result<bool, ProviderError> {
    match supplier.find(Lookup::Id(name)).await? {
        Some(found) if !found.is_owned_by(owner) => Err(supplier.provider().refuse(name, Refusal::State("the account already has a bucket with the name"))),
        found => Ok(found.is_some()),
    }
}

fn readable<T>(setting: &Result<T, ProviderError>, is_needed: bool) -> Result<Option<&T>, Refusal> {
    match setting {
        Ok(held) => Ok(Some(held)),
        Err(_) if !is_needed => Ok(None),
        Err(error) if is_unsupported(error) => Err(Refusal::Unsupported("the store has no such setting")),
        Err(_) => Err(Refusal::State("a setting of the bucket was not read")),
    }
}

fn is_unsupported_setting<T>(setting: &Result<T, ProviderError>) -> bool { setting.as_ref().is_err_and(is_unsupported) }

fn replace_managed<T: Clone>(held: &[T], is_owned: impl Fn(&T) -> bool, stated: impl IntoIterator<Item = T>, is_same: impl Fn(&T, &T) -> bool) -> Option<Vec<T>> {
    let stated = stated.into_iter().collect::<Vec<_>>();
    let (owned, others): (Vec<_>, Vec<_>) = held.iter().partition(|rule| is_owned(rule));
    let is_held = owned.len() == stated.len() && stated.iter().all(|expected| owned.iter().any(|actual| is_same(actual, expected)));
    (!is_held).then(|| others.into_iter().cloned().chain(stated).collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::retention::{ObjectLock, RetentionState};
