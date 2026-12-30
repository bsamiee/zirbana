use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::operation::{create_bucket::CreateBucketError, head_bucket::HeadBucketError};
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CorsRule, CreateBucketConfiguration, Delete, LifecycleRule, ObjectIdentifier, ObjectOwnership, PublicAccessBlockConfiguration, Tag,
    Tagging, VersioningConfiguration,
};
use futures::{StreamExt, TryFutureExt, TryStreamExt, future, stream};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{self, SafeMutationRetries};
use zirbana_accounts::{
    Answer, Comparison, Discovery, Guarantees, Idempotency, Identity, Location, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope,
    Submission, Supplier, present,
};

use self::{access::Access, lifecycle::Lifecycle, retention::ObjectLock};
use crate::capabilities::{Capabilities, Versioning};
use crate::endpoint::Endpoint;
use crate::objects::{is_missing_object, unique_version, write_objects};
use crate::s3::{ObjectStorage, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

mod access;
pub mod backblaze;
mod changes;
pub mod cloudflare;
mod cors;
mod lifecycle;
mod retention;
mod settings;

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 8;

const UNREPRESENTABLE: Refusal = Refusal::Invalid("the store cannot represent the settings");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SPECIFICATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Versions {
    #[default]
    Unchanged,
    Enabled,
    Suspended,
    Locked,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BucketSpec {
    pub public: bool,
    pub versions: Versions,
    pub expiration_days: Option<NonZero<u16>>,
    pub origins: BTreeSet<String>,
}

impl BucketSpec {
    fn admitted(&self, capabilities: Capabilities) -> Result<(), Refusal> {
        match (self.versions, capabilities.versioning) {
            (Versions::Unchanged, _) => Ok(()),
            (Versions::Locked, _) => capabilities.require_retention().map(drop),
            (Versions::Suspended, Versioning::Always) => Err(Refusal::Unsupported("the store keeps the versions of every bucket")),
            (Versions::Enabled | Versions::Suspended, _) => capabilities.require_versions(),
        }
    }
}

// --- [RULES]

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum ManagedRule {
    #[strum(to_string = "PublicRead")]
    PublicRead,
    Expiration,
    BrowserAccess,
    Retention,
}

impl ManagedRule {
    fn id(self) -> &'static str { self.into() }

    fn names(self, id: Option<&str>) -> bool { id == Some(self.id()) }
}

// --- [OBSERVATION]

#[derive(Debug)]
pub(crate) enum Reading<T> {
    Known(T),
    Unsupported,
    Unread(ProviderError),
}

impl<T> From<Result<T, ProviderError>> for Reading<T> {
    fn from(answer: Result<T, ProviderError>) -> Self {
        match answer {
            Ok(setting) => Self::Known(setting),
            Err(error) if is_unsupported(&error) => Self::Unsupported,
            Err(error) => Self::Unread(error),
        }
    }
}

impl<T> Reading<T> {
    fn map<U>(self, describe: impl FnOnce(T) -> U) -> Reading<U> {
        match self {
            Self::Known(setting) => Reading::Known(describe(setting)),
            Self::Unsupported => Reading::Unsupported,
            Self::Unread(error) => Reading::Unread(error),
        }
    }

    pub(crate) const fn known(&self) -> Option<&T> { if let Self::Known(setting) = self { Some(setting) } else { None } }

    const fn failure(&self) -> Option<&ProviderError> { if let Self::Unread(error) = self { Some(error) } else { None } }

    const fn supported(&self) -> Result<Option<&T>, Refusal> {
        match self {
            Self::Known(setting) => Ok(Some(setting)),
            Self::Unsupported => Ok(None),
            Self::Unread(_) => Err(Refusal::State("a setting of the bucket was not read")),
        }
    }

    fn required(&self) -> Result<&T, Refusal> { self.supported()?.ok_or(Refusal::Unsupported("the store has no such setting")) }

    fn required_for<Desired>(&self, desired: Option<Desired>) -> Result<Option<&T>, Refusal> { desired.map_or_else(|| Ok(self.known()), |_| self.required().map(Some)) }

    fn required_by<Desired>(&self, spec: Option<&BucketSpec>, desired: Option<Desired>) -> Result<Option<&T>, Refusal> { spec.map_or_else(|| self.supported(), |_| self.required_for(desired)) }
}

#[derive(Debug, schemars::JsonSchema)]
#[schemars(with = "BucketSettings<'static>")]
pub struct Bucket {
    pub(crate) access: Reading<Access> = Reading::Known(Access::Policy(None)),
    pub(crate) public_access_block: Reading<Option<PublicAccessBlockConfiguration>> = Reading::Known(None),
    pub(crate) versioning: Reading<Option<BucketVersioningStatus>> = Reading::Known(None),
    pub(crate) lifecycle: Reading<Vec<LifecycleRule>> = Reading::Known(Vec::new()),
    pub(crate) cors: Reading<Vec<CorsRule>> = Reading::Known(Vec::new()),
    pub(crate) object_lock: Reading<Option<ObjectLock>> = Reading::Known(None),
    pub(crate) retention: Reading<RetentionState> = Reading::Known(RetentionState::active(None)),
    pub(crate) encryption: Reading<BTreeSet<String>> = Reading::Known(BTreeSet::new()),
}

impl Resource for Bucket {
    type Change<'input> = BucketSpec;
    type Request<'input> = (&'input str, &'input BucketSpec);
    type Capabilities = Capabilities;

    const KIND: &'static str = "bucket";

    fn compare(bucket: &Observation<Self>, change: &BucketSpec, provider: Provider, capabilities: Capabilities) -> Comparison {
        match bucket.observed.changes(&bucket.identity.id, Some(change), provider, capabilities) {
            Ok(changes) => Comparison { differences: changes.iter().map(|needed| bucket.observed.difference(needed)).collect(), ..Comparison::default() },
            Err(errors) => Comparison { refusal: Some(errors.first().refusal().unwrap_or(UNREPRESENTABLE)), ..Comparison::default() },
        }
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Expected,
    Another,
    Unknown,
}

// --- [WRITES]

trait Setting<Store>: PartialEq + Sized {
    fn read(store: &Store, bucket: &str) -> impl Future<Output = Result<Self, ProviderError>> + Send;

    fn write(self, store: &Store, bucket: &str) -> impl Future<Output = Result<(), ProviderError>> + Send;
}

struct Deletion {
    key: String,
    version: Option<String>,
    etag: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVISIONS]

async fn revise<Store: Scope, T: Setting<Store>>(store: &Store, bucket: &str, merged: impl Fn(&T) -> Result<Option<T>, Refusal>) -> Result<bool, ProviderError> {
    let merged = |current: &T| merged(current).map_err(|refusal| store.provider().refuse(bucket, refusal));
    let first = T::read(store, bucket).await?;
    let Some(desired) = merged(&first)? else { return Ok(false) };
    let written = desired.write(store, bucket).await;
    let settled = match T::read(store, bucket).await.and_then(|current| Ok((merged(&current)?, current))) {
        Ok((None, _)) => Ok(()),
        Ok((Some(_), current)) if current == first => written,
        Ok((Some(again), _)) => again.write(store, bucket).await,
        Err(unread) => written.and(Err(unread.unconfirmed())),
    };
    settled.map(|()| true)
}

fn replace_managed<T: Clone>(current: &[T], is_owned: impl Fn(&T) -> bool, desired: impl IntoIterator<Item = T>, is_same: impl Fn(&T, &T) -> bool) -> Option<Vec<T>> {
    let desired = desired.into_iter().collect::<Vec<_>>();
    let (owned, others): (Vec<_>, Vec<_>) = current.iter().partition(|rule| is_owned(rule));
    let is_current = owned.len() == desired.len() && desired.iter().all(|expected| owned.iter().any(|actual| is_same(actual, expected)));
    (!is_current).then(|| others.into_iter().cloned().chain(desired).collect())
}

// --- [TAGS]

fn pairs(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().map(|tag| (tag.key(), tag.value())) }

impl Setting<ObjectStorage> for Vec<Tag> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        Ok(store.read("read the bucket's tags", store.s3.get_bucket_tagging().bucket(bucket).send()).await?.map_or_default(|answer| answer.tag_set))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's tags";
        match Tagging::builder().set_tag_set(Some(self)).build() {
            Ok(tags) if tags.tag_set.is_empty() => store.write("delete the bucket's tags", store.s3.delete_bucket_tagging().bucket(bucket).send()).await,
            Ok(tags) => store.write(WRITE, store.s3.put_bucket_tagging().bucket(bucket).tagging(tags).send()).await,
            Err(error) => Err(ProviderError::sdk(store.provider, WRITE)(error)),
        }
    }
}

impl ObjectStorage {
    async fn tag(&self, bucket: &str, marks: impl Fn(&[Tag]) -> Result<BTreeMap<String, Option<String>>, Refusal>) -> Result<(), ProviderError> {
        let merged = |tags: &Vec<Tag>| {
            let marks = marks(tags)?;
            let desired = marks.iter().filter_map(|(key, mark)| Some(Tag::builder().key(key).value(mark.as_deref()?).build()));
            let desired = desired.collect::<Result<Vec<_>, _>>().map_err(|_| UNREPRESENTABLE)?;
            Ok(replace_managed(tags, |tag| marks.contains_key(tag.key()), desired, PartialEq::eq))
        };
        revise(self, bucket, merged).await.map(drop)
    }
}

// --- [BUCKETS]

impl ObjectStorage {
    pub async fn bucket_names(&self) -> Result<BTreeSet<String>, ProviderError> {
        self.list_buckets(None).await?.into_iter().map(|bucket| bucket.name.filter(|name| !name.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider, "a listed bucket"))).collect()
    }

    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let settings = async {
            futures::join!(
                self.locate_bucket(name),
                self.setting::<Option<Value>>(name),
                self.setting::<Option<PublicAccessBlockConfiguration>>(name),
                self.versioning(name),
                self.setting::<Lifecycle>(name),
                self.setting::<Vec<CorsRule>>(name),
                self.setting::<Option<ObjectLock>>(name),
                Vec::<Tag>::read(self, name),
                self.encryption(name),
            )
        };
        let (located, policy, public_access_block, versioning, lifecycle, cors, object_lock, tags, encryption) = Box::pin(settings).await;
        let Some(storage) = located? else { return Ok(None) };
        if storage.s3.config().region() != self.s3.config().region() {
            return Box::pin(storage.bucket(name)).await;
        }
        let owner = tags.as_ref().ok().and_then(|tags| Owner::among(pairs(tags)));
        let observed = Bucket {
            access: policy.map(Access::Policy),
            public_access_block,
            versioning: versioning.into(),
            lifecycle: lifecycle.map(|lifecycle| lifecycle.rules),
            cors,
            object_lock,
            retention: tags.and_then(|tags| RetentionState::read(self.provider, pairs(&tags))).into(),
            encryption: encryption.into(),
        };
        Ok(Some(Observation { name: Some(name.to_owned()), location: storage.location, ..Observation::new(name, name, owner, true, observed) }))
    }

    async fn setting<T: Setting<Self>>(&self, bucket: &str) -> Reading<T> { T::read(self, bucket).await.into() }

    pub async fn holder(&self, name: &str, account: &str) -> Result<Holder, ProviderError> {
        match (&self.account, self.provider) {
            (Some(owner), _) => Ok(if owner == account { Holder::Expected } else { Holder::Another }),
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

    pub(crate) async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(public) => self.set_public(name, *public).await,
            BucketChange::IgnorePublicAcls => self.ignore_public_acls(name).await,
            BucketChange::PutVersioning(status) => {
                let versioning = VersioningConfiguration::builder().status(status.clone()).build();
                self.write("write the bucket's versioning", self.s3.put_bucket_versioning().bucket(name).versioning_configuration(versioning).send()).await
            }
            BucketChange::PutObjectLock { retention_days } => self.set_default_retention(name, *retention_days).await,
            BucketChange::RetainVersions { days } => self.extend_retention(name, *days).await,
            BucketChange::Expire(expiration) => self.expire(name, *expiration).await,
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
                    && self.s3.config().region().is_none_or(|current| current.as_ref() != region.as_str()) =>
                Ok(Some(self.at(Some(&region)))),
            Err(error) => Err(ProviderError::unread(name)(self.read_error(FIND)(error))),
        }
    }

    pub(crate) async fn versioning(&self, name: &str) -> Result<Option<BucketVersioningStatus>, ProviderError> {
        self.s3.get_bucket_versioning().bucket(name).send().await.map(|answer| answer.status).map_err(self.read_error("read the bucket's versioning"))
    }

    async fn encryption(&self, name: &str) -> Result<BTreeSet<String>, ProviderError> {
        let answer = self.read("read the bucket's encryption", self.s3.get_bucket_encryption().bucket(name).send()).await?;
        let rules = answer.and_then(|answer| answer.server_side_encryption_configuration).into_iter().flat_map(|configuration| configuration.rules);
        Ok(rules.filter_map(|rule| Some(rule.apply_server_side_encryption_by_default?.sse_algorithm.as_str().to_owned())).collect())
    }

    async fn list_buckets(&self, prefix: Option<&str>) -> Result<Vec<types::Bucket>, ProviderError> {
        const PAGE: i32 = 10_000;
        let region = self.location.region.clone().filter(|_| self.provider == Provider::Aws);
        let pages = self.s3.list_buckets().set_prefix(prefix.map(str::to_owned)).set_bucket_region(region).into_paginator().page_size(PAGE).items().send();
        pages.try_collect().await.map_err(self.read_error("list the buckets of the account"))
    }

    async fn read_listed(&self, native: types::Bucket) -> Result<Option<Observation<Bucket>>, ProviderError> {
        self.at(native.bucket_region()).bucket(native.name().unwrap_or_default()).await.map(|bucket| bucket.map(|bucket| self.with_listed_identity(&native, bucket)))
    }

    fn with_listed_identity(&self, native: &types::Bucket, bucket: Observation<Bucket>) -> Observation<Bucket> {
        let created = native.creation_date().filter(|_| self.provider != Provider::Aws).map(ToString::to_string);
        Observation { identity: Identity { immutable: created.unwrap_or(bucket.identity.immutable), ..bucket.identity }, ..bucket }
    }
}

// --- [DELETION]

impl ObjectStorage {
    pub async fn delete_bucket(&self, name: &str) -> Result<(), ProviderError> { present(self.write("delete the bucket", self.s3.delete_bucket().bucket(name).send()).await).map(drop) }

    pub async fn empty(&self, bucket: &str) -> Result<(), ProviderError> {
        const CONCURRENT_REQUESTS: NonZero<usize> = NonZero::new(64).unwrap();
        const LARGEST_BATCH: usize = 1_000;
        const LARGEST_LISTING: usize = CONCURRENT_REQUESTS.get() * LARGEST_BATCH;
        loop {
            let deletions = match Box::pin(self.deletions(bucket, LARGEST_LISTING)).await {
                Err(error) if error.status() == Some(StatusCode::NOT_FOUND) && self.locate_bucket(bucket).await?.is_none() => break Ok(()),
                deletions => deletions?,
            };
            let is_last = deletions.len() < LARGEST_LISTING;
            let unaborted = self.abort_uploads(bucket, "", |_, _| true, CONCURRENT_REQUESTS).await?;
            unaborted.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))?;
            let is_batched = |deletion: &Deletion| self.capabilities.batched_deletes && (deletion.version.is_none() || deletion.etag.is_none());
            let (batched, conditional): (Vec<_>, Vec<_>) = deletions.into_iter().partition(is_batched);
            write_objects(batched.chunks(LARGEST_BATCH).map(|batch| self.delete_batch(bucket, batch)), CONCURRENT_REQUESTS).await?;
            let deleting = conditional.into_iter().map(async |Deletion { key, version, etag }| self.remove_object(bucket, &key, version.as_deref(), etag, true).await);
            write_objects(deleting, CONCURRENT_REQUESTS).await?;
            if is_last {
                break Ok(());
            }
        }
    }

    async fn deletions(&self, bucket: &str, limit: usize) -> Result<Vec<Deletion>, ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}"));
        let require_key = |key: Option<String>| key.filter(|key| !key.is_empty()).ok_or_else(incomplete);
        let has_conditions = self.capabilities.conditional_deletes.is_requested();
        let condition = |etag: Option<String>| has_conditions.then(|| etag.filter(|etag| !etag.is_empty() && etag != "*").ok_or_else(incomplete)).transpose();
        if !self.capabilities.keeps_versions() || matches!(self.versioning(bucket).await, Ok(None)) {
            let objects = self.list_objects(bucket, "");
            return objects.and_then(async |object| Ok(Deletion { key: require_key(object.key)?, version: None, etag: condition(object.e_tag)? })).take(limit).try_collect().await;
        }
        let versions = self.list_object_versions(bucket, "").and_then(async |entry| {
            let (key, version, etag) = entry.either(|object| (object.key, object.version_id, Some(object.e_tag)), |marker| (marker.key, marker.version_id, None));
            let version = version.filter(|id| !id.is_empty()).ok_or_else(incomplete)?;
            let etag = etag.filter(|_| unique_version(Some(&version)).is_none()).map(condition).transpose()?.flatten();
            Ok(Deletion { key: require_key(key)?, version: Some(version), etag })
        });
        versions.take(limit).try_collect().await
    }

    async fn delete_batch(&self, bucket: &str, batch: &[Deletion]) -> Result<(), ProviderError> {
        const DELETE: &str = "delete the objects of the bucket";
        let objects = batch.iter().map(|Deletion { key, version, etag }| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).set_e_tag(etag.clone()).build());
        let delete = objects.collect::<Result<Vec<_>, _>>().and_then(|objects| Delete::builder().set_objects(Some(objects)).quiet(true).build());
        let delete = delete.map_err(ProviderError::sdk(self.provider, DELETE))?;
        let request = self.s3.delete_objects().bucket(bucket).delete(delete).set_bypass_governance_retention(self.capabilities.longest_retention_days.map(|_| true));
        let answer = request.send().await.map_err(self.write_error(DELETE))?;
        let failed = answer.errors.unwrap_or_default().into_iter().find(|error| !is_missing_object(error.code()));
        failed.map_or(Ok(()), |error| {
            let reason = format!("{}: {}", error.key().unwrap_or_default(), error.message().or(error.code()).unwrap_or("the store gave no reason"));
            Err(Answer { status: error.code().and_then(aws_sdk::status), ..Answer::default() }.error(self.provider, DELETE, reason))
        })
    }
}

// --- [SUPPLIERS]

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
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: if self.provider == Provider::Aws { Ownership::Writable } else { Ownership::Unrecorded }, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { self.capabilities }

    fn list(&self) -> Discovery<'_, Bucket> {
        let buckets = stream::once(self.list_buckets(None)).map_ok(|buckets| stream::iter(buckets).map(|native| self.read_listed(native)).buffered(CONCURRENT_READS));
        buckets.try_flatten().try_filter_map(async |bucket| Ok(bucket)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match (lookup, self.provider) {
            (Lookup::Owner(_), _) => lookup.select(self.provider, self.list()).await,
            (Lookup::Id(name), Provider::Aws) => self.bucket(name).await,
            (Lookup::Id(name), _) => {
                let (listed, bucket) = future::join(self.list_buckets(Some(name)), self.bucket(name)).await;
                match listed?.iter().find(|native| native.name() == Some(name)) {
                    Some(native) => Ok(bucket?.map(|bucket| self.with_listed_identity(native, bucket))),
                    None => Ok(None),
                }
            }
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        const CREATE: &str = "create the bucket";
        self.require(name, spec.admitted(self.capabilities))?;
        if self.locate_bucket(name).await?.is_some() && has_owned_bucket(self, name, owner).await? {
            return Ok(Submission::new(name, None));
        }
        let is_marked = self.guarantees().ownership == Ownership::Writable;
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(ProviderError::sdk(self.provider, CREATE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, Endpoint::AUTOMATIC_REGION | "us-east-1"));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration);
        let request = request.set_object_lock_enabled_for_bucket((spec.versions == Versions::Locked).then_some(true));
        let once = request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).customize().config_override(Builder::new().retry_classifier(SafeMutationRetries));
        match once.send().await {
            Err(error) if error.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, None)),
            answer => answer.map(|_| Submission::new(name, None)).map_err(self.write_error(CREATE)),
        }
    }

    async fn mark(&self, bucket: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let marks = |_: &[Tag]| Ok(BTreeMap::from([(Owner::KEY.to_owned(), Some(owner.to_string()))]));
        self.at(bucket.location.region.as_deref()).tag(&bucket.identity.id, marks).await.map(|()| None)
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, storage) = (&bucket.identity.id, self.at(bucket.location.region.as_deref()));
        let changes = bucket.observed.desired_changes(name, spec, self.provider, self.capabilities)?;
        let sending = changes.iter().map(|change| storage.change_bucket(name, change).map_ok(|()| None)).collect::<Vec<_>>();
        MutationBatch::default().then_each(sending).await.map(|sent| sent.operation)
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.at(bucket.location.region.as_deref()).delete_bucket(&bucket.identity.id).await.map(|()| None)
    }
}

async fn has_owned_bucket(supplier: &dyn Supplier<Bucket>, name: &str, owner: Uuid) -> Result<bool, ProviderError> {
    match supplier.find(Lookup::Id(name)).await? {
        Some(bucket) if !bucket.is_owned_by(owner) => Err(supplier.provider().refuse(name, Refusal::State("the account already has a bucket with the name"))),
        bucket => Ok(bucket.is_some()),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::changes::BucketChange;
pub(crate) use self::retention::RetentionState;
pub use self::settings::{AclBlock, BucketSettings, ObjectLockSettings, PublicAccessBlock};
