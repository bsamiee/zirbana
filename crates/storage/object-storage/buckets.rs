use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::operation::{create_bucket::CreateBucketError, head_bucket::HeadBucketError};
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CorsRule, CreateBucketConfiguration, Delete, ObjectIdentifier, ObjectOwnership, PublicAccessBlockConfiguration, Tag, Tagging,
    VersioningConfiguration,
};
use futures::{StreamExt, TryStreamExt, future, stream};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::policies::Policy;
use zirbana_accounts::aws_sdk::{self, SafeMutationRetries, read_error, write_error};
use zirbana_accounts::{
    Answer, Comparison, Condition, Discovery, Guarantees, Idempotency, Identity, Location, Lookup, Mutations, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource,
    Scope, Submission, Supplier, present,
};

use self::access::{Access, merge_public_acls};
use self::changes::Setting;
use self::retention::ObjectLock;
use self::rules::{Lifecycle, merge_browser_rule};
use crate::capabilities::{Capabilities, Versioning};
use crate::endpoint::{Endpoint, REGION};
use crate::objects::{comparable_etag, is_missing_object, unique_version, write_objects};
use crate::s3::{ObjectStorage, is_unsupported};

// --- [MODULES] -------------------------------------------------------------------------

mod access;
pub mod backblaze;
mod changes;
pub mod cloudflare;
mod retention;
mod rules;
mod settings;

// --- [VALUES] --------------------------------------------------------------------------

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
    pub unfinished_upload_days: Option<NonZero<u16>>,
    pub origins: BTreeSet<String>,
}

impl BucketSpec {
    pub const UNFINISHED_UPLOAD_DAYS: NonZero<u16> = NonZero::new(7).unwrap();

    fn admitted(&self, capabilities: Capabilities) -> Result<(), Refusal> {
        match (self.versions, capabilities.versioning) {
            (Versions::Unchanged, _) => Ok(()),
            (Versions::Locked, _) => capabilities.require_retention().map(drop),
            (Versions::Suspended, Versioning::Always) => Err(Refusal::Unsupported("the store keeps the versions of every bucket")),
            (Versions::Enabled | Versions::Suspended, _) => capabilities.require_versions(),
        }
    }
}

// --- [OBSERVATION]

#[derive(Clone, Copy)]
enum Need {
    Optional,
    Read,
    Support,
}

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
    pub(crate) const fn known(&self) -> Option<&T> { if let Self::Known(setting) = self { Some(setting) } else { None } }

    const fn failure(&self) -> Option<&ProviderError> { if let Self::Unread(error) = self { Some(error) } else { None } }

    const fn read(&self, need: Need) -> Result<Option<&T>, Refusal> {
        match (self, need) {
            (Self::Known(setting), _) => Ok(Some(setting)),
            (Self::Unread(_), Need::Read | Need::Support) => Err(Refusal::State("a setting of the bucket was not read")),
            (Self::Unsupported, Need::Support) => Err(Refusal::Unsupported("the store has no such setting")),
            (Self::Unread(_), Need::Optional) | (Self::Unsupported, Need::Optional | Need::Read) => Ok(None),
        }
    }
}

#[derive(Debug, schemars::JsonSchema)]
#[schemars(with = "BucketSettings<'static>")]
pub struct Bucket {
    pub(crate) access: Reading<Access> = Reading::Known(Access::Policy(None)),
    pub(crate) public_access_block: Reading<Option<PublicAccessBlockConfiguration>> = Reading::Known(None),
    pub(crate) versioning: Reading<Option<BucketVersioningStatus>> = Reading::Known(None),
    pub(crate) lifecycle: Reading<Lifecycle> = Reading::Known(Lifecycle { rules: Vec::new(), smallest_transition: None }),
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

    fn compare(bucket: &Observation<Self>, change: &BucketSpec, capabilities: Capabilities) -> Comparison {
        match bucket.observed.changes(&bucket.identity.id, Some(change), capabilities) {
            Ok(changes) => Comparison { differences: changes.into_iter().map(|change| change.difference).collect(), ..Comparison::default() },
            Err(refusal) => Comparison { refusal: Some(refusal), ..Comparison::default() },
        }
    }
}

// --- [WRITES]

trait Document<Store>: PartialEq + Sized {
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

async fn revise<Store: Scope, T: Document<Store>>(store: &Store, bucket: &str, merged: impl Fn(&T) -> Result<Option<T>, Refusal>) -> Result<bool, ProviderError> {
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

fn planned(supplier: &dyn Supplier<Bucket>, Observation { identity: Identity { id, .. }, observed, .. }: &Observation<Bucket>, spec: &BucketSpec) -> Result<Vec<Change>, ProviderError> {
    observed.changes(id, Some(spec), supplier.capabilities()).map_err(|refusal| match observed.access.known() {
        Some(Access::Served(domain)) => supplier.provider().refuse(format_args!("{id} at {domain}"), refusal),
        Some(Access::Policy(_) | Access::Switch(_)) | None => supplier.provider().refuse(id, refusal),
    })
}

// --- [MARKS]

impl Document<ObjectStorage> for BTreeMap<String, String> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        Ok(store.read(store.s3.get_bucket_tagging().bucket(bucket).send()).await?.map_or_default(|answer| answer.tag_set.into_iter().map(|tag| (tag.key, tag.value)).collect()))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        if self.is_empty() {
            return store.write(store.s3.delete_bucket_tagging().bucket(bucket).send()).await;
        }
        let tags = self.into_iter().map(|(key, mark)| Tag::builder().key(key).value(mark).build()).collect::<Result<_, _>>();
        let tags = tags.and_then(|tags| Tagging::builder().set_tag_set(Some(tags)).build()).map_err(|_| store.provider.refuse(bucket, UNREPRESENTABLE))?;
        store.write(store.s3.put_bucket_tagging().bucket(bucket).tagging(tags).send()).await
    }
}

fn marked(current: BTreeMap<String, String>, changes: impl IntoIterator<Item = (String, Option<String>)>) -> BTreeMap<String, String> {
    let marks = current.into_iter().map(|(key, mark)| (key, Some(mark))).chain(changes).collect::<BTreeMap<_, _>>();
    marks.into_iter().filter_map(|(key, mark)| Some((key, mark?))).collect()
}

impl ObjectStorage {
    async fn tag<Changes>(&self, bucket: &str, changes: impl Fn(&BTreeMap<String, String>) -> Result<Changes, Refusal>) -> Result<(), ProviderError>
    where Changes: IntoIterator<Item = (String, Option<String>)> {
        let merged = |current: &BTreeMap<String, String>| {
            let next = marked(current.clone(), changes(current)?);
            Ok((next != *current).then_some(next))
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
                Option::<Policy>::read(self, name),
                Option::<PublicAccessBlockConfiguration>::read(self, name),
                self.versioning(name),
                Lifecycle::read(self, name),
                Vec::<CorsRule>::read(self, name),
                Option::<ObjectLock>::read(self, name),
                BTreeMap::<String, String>::read(self, name),
                self.encryption(name),
            )
        };
        let (located, policy, public_access_block, versioning, lifecycle, cors, object_lock, marks, encryption) = Box::pin(settings).await;
        let Some(storage) = located? else { return Ok(None) };
        if storage.s3.config().region() != self.s3.config().region() {
            return Box::pin(storage.bucket(name)).await;
        }
        let owner = marks.as_ref().ok().and_then(Owner::among);
        let observed = Bucket {
            access: policy.map(Access::Policy).into(),
            public_access_block: public_access_block.into(),
            versioning: versioning.into(),
            lifecycle: lifecycle.into(),
            cors: cors.into(),
            object_lock: object_lock.into(),
            retention: marks.and_then(|marks| RetentionState::read(self.provider, &marks)).into(),
            encryption: encryption.into(),
        };
        Ok(Some(Observation { name: Some(name.to_owned()), location: storage.location, ..Observation::new(name, name, owner, Condition::Ready, observed) }))
    }

    pub async fn is_held_by(&self, name: &str, account: &str) -> Result<Option<bool>, ProviderError> {
        let is_denied = |error: &ProviderError| error.status() == Some(StatusCode::FORBIDDEN);
        let located = match (&self.account, self.provider) {
            (Some(owner), _) => return Ok(Some(owner == account)),
            (None, Provider::Aws) => self.locate_bucket(name).await,
            (None, _) => return Ok(None),
        };
        let located = match located {
            Err(error) if is_denied(&error) => return Ok(None),
            located => located?.ok_or_else(|| self.provider.refuse(name, Refusal::Absent))?,
        };
        match located.s3.head_bucket().bucket(name).expected_bucket_owner(account).send().await.map_err(read_error(self.provider)) {
            Err(error) if is_denied(&error) => Ok(Some(false)),
            owned => owned.map(|_| Some(true)),
        }
    }

    pub(crate) async fn change_bucket(&self, name: &str, change: &Change) -> Result<(), ProviderError> {
        let changed = match &change.setting {
            Setting::Public(public) => self.set_public(name, *public).await,
            Setting::IgnoredAcls => revise(self, name, |block: &Option<PublicAccessBlockConfiguration>| Ok(merge_public_acls(block.as_ref()).map(Some))).await,
            Setting::Expiration(expiration) => revise(self, name, |lifecycle: &Lifecycle| expiration.merge(lifecycle)).await,
            Setting::Origins(origins) => revise(self, name, |rules: &Vec<CorsRule>| merge_browser_rule(rules, origins)).await,
            Setting::Retention(days) => return self.set_default_retention(name, *days).await,
            Setting::RetainedVersions(days) => return self.extend_retention(name, *days).await,
            Setting::Versioning(status) => {
                let versioning = VersioningConfiguration::builder().status(status.clone()).build();
                return self.write(self.s3.put_bucket_versioning().bucket(name).versioning_configuration(versioning).send()).await;
            }
        };
        changed.map(drop)
    }

    async fn locate_bucket(&self, name: &str) -> Result<Option<Self>, ProviderError> {
        match self.s3.head_bucket().bucket(name).send().await {
            Ok(head) => Ok(Some(Self { location: Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None }, ..self.clone() })),
            Err(error) if error.as_service_error().is_some_and(HeadBucketError::is_not_found) => Ok(None),
            Err(error)
                if let Some(region) = error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).map(str::to_owned)
                    && self.s3.config().region().is_none_or(|current| current.as_ref() != region.as_str()) =>
                Ok(Some(self.at(Some(&region)))),
            Err(error) => Err(ProviderError::unread(format_args!("bucket {name}, which is answered alike when it is missing and when it is denied,"))(read_error(self.provider)(error))),
        }
    }

    pub(crate) async fn versioning(&self, name: &str) -> Result<Option<BucketVersioningStatus>, ProviderError> {
        self.s3.get_bucket_versioning().bucket(name).send().await.map(|answer| answer.status).map_err(read_error(self.provider))
    }

    async fn encryption(&self, name: &str) -> Result<BTreeSet<String>, ProviderError> {
        let answer = self.read(self.s3.get_bucket_encryption().bucket(name).send()).await?;
        let rules = answer.and_then(|answer| answer.server_side_encryption_configuration).into_iter().flat_map(|configuration| configuration.rules);
        Ok(rules.filter_map(|rule| Some(rule.apply_server_side_encryption_by_default?.sse_algorithm.as_str().to_owned())).collect())
    }

    async fn list_buckets(&self, prefix: Option<&str>) -> Result<Vec<types::Bucket>, ProviderError> {
        const PAGE: i32 = 10_000;
        let region = self.location.region.clone().filter(|_| self.provider == Provider::Aws);
        let pages = self.s3.list_buckets().set_prefix(prefix.map(str::to_owned)).set_bucket_region(region).into_paginator().page_size(PAGE).items().send();
        pages.try_collect().await.map_err(read_error(self.provider))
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
    pub async fn delete_bucket(&self, name: &str) -> Result<(), ProviderError> { present(self.write(self.s3.delete_bucket().bucket(name).send()).await).map(drop) }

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
        let has_conditions = self.capabilities.conditional_deletes.is_requested();
        let deletion = |key: Option<String>, version: Option<String>, compared: Option<_>| {
            let etag = compared.filter(|_| has_conditions).map(|etag| comparable_etag(etag).ok_or_else(incomplete)).transpose()?;
            Ok(Deletion { key: key.filter(|key| !key.is_empty()).ok_or_else(incomplete)?, version, etag })
        };
        if !self.capabilities.keeps_versions() || matches!(self.versioning(bucket).await, Ok(None)) {
            return self.list_objects(bucket, "").and_then(async |object| deletion(object.key, None, Some(object.e_tag))).take(limit).try_collect().await;
        }
        let versions = self.list_object_versions(bucket, "").and_then(async |entry| {
            let (key, version, etag) = entry.either(|object| (object.key, object.version_id, Some(object.e_tag)), |marker| (marker.key, marker.version_id, None));
            let version = version.filter(|id| !id.is_empty()).ok_or_else(incomplete)?;
            let compared = etag.filter(|_| unique_version(Some(&version)).is_none());
            deletion(key, Some(version), compared)
        });
        versions.take(limit).try_collect().await
    }

    async fn delete_batch(&self, bucket: &str, batch: &[Deletion]) -> Result<(), ProviderError> {
        let objects = batch.iter().map(|Deletion { key, version, etag }| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).set_e_tag(etag.clone()).build());
        let delete = objects.collect::<Result<Vec<_>, _>>().and_then(|objects| Delete::builder().set_objects(Some(objects)).quiet(true).build());
        let delete = delete.map_err(|_| self.provider.refuse(bucket, UNREPRESENTABLE))?;
        let request = self.s3.delete_objects().bucket(bucket).delete(delete).set_bypass_governance_retention(self.capabilities.longest_retention_days.map(|_| true));
        let answer = request.send().await.map_err(write_error(self.provider))?;
        let failed = answer.errors.unwrap_or_default().into_iter().find(|error| !is_missing_object(error.code()));
        failed.map_or(Ok(()), |error| {
            let reason = format!("{}: {}", error.key().unwrap_or_default(), error.message().or(error.code()).unwrap_or("the store gave no reason"));
            Err(Answer { status: error.code().and_then(aws_sdk::status), ..Answer::default() }.error(self.provider, format!("empty {bucket}"), reason))
        })
    }
}

// --- [SUPPLIERS]

#[async_trait]
impl Scope for ObjectStorage {
    fn provider(&self) -> Provider { self.provider }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        let answer = self.s3.list_buckets().max_buckets(1).send().await.map_err(read_error(self.provider))?;
        Ok(answer.owner.and_then(|owner| owner.id))
    }
}

#[async_trait]
impl Supplier<Bucket> for ObjectStorage {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: if self.provider == Provider::Aws { Ownership::Writable } else { Ownership::Unrecorded }, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { self.capabilities }

    fn list(&self) -> Discovery<'_, Bucket> {
        let buckets = stream::once(self.list_buckets(None)).map_ok(|buckets| stream::iter(buckets).map(|native| self.read_listed(native)).buffered(self.limits().concurrency.get()));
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

    fn check(&self, (name, spec): &<Bucket as Resource>::Request<'_>) -> Result<(), ProviderError> { self.require(name, spec.admitted(self.capabilities)) }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if self.locate_bucket(name).await?.is_some() && has_owned_bucket(self, name, owner).await? {
            return Ok(Submission::new(name, ()));
        }
        let is_marked = self.guarantees().ownership == Ownership::Writable;
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(|_| self.provider.refuse(name, UNREPRESENTABLE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, Endpoint::AUTOMATIC_REGION | REGION));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration);
        let request = request.set_object_lock_enabled_for_bucket((spec.versions == Versions::Locked).then_some(true));
        let once = request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).customize().config_override(Builder::new().retry_classifier(SafeMutationRetries));
        match once.send().await {
            Err(error) if error.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, ())),
            answer => answer.map(|_| Submission::new(name, ())).map_err(write_error(self.provider)),
        }
    }

    async fn mark(&self, bucket: &Observation<Bucket>, owner: Uuid) -> Result<Operation, ProviderError> {
        let mark = |_: &BTreeMap<String, String>| Ok([(Owner::KEY.to_owned(), Some(owner.to_string()))]);
        self.at(bucket.location.region.as_deref()).tag(&bucket.identity.id, mark).await.map(Operation::from)
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (changes, storage) = (planned(self, bucket, spec)?, self.at(bucket.location.region.as_deref()));
        Mutations::new().then_each(changes.iter().map(|change| storage.change_bucket(&bucket.identity.id, change))).await
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Operation, ProviderError> {
        self.at(bucket.location.region.as_deref()).delete_bucket(&bucket.identity.id).await.map(Operation::from)
    }
}

async fn has_owned_bucket(supplier: &dyn Supplier<Bucket>, name: &str, owner: Uuid) -> Result<bool, ProviderError> {
    match supplier.find(Lookup::Id(name)).await? {
        Some(bucket) if !bucket.is_owned_by(owner) => Err(supplier.provider().refuse(name, Refusal::State("the account already has a bucket with the name"))),
        bucket => Ok(bucket.is_some()),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::changes::Change;
pub(crate) use self::retention::RetentionState;
pub use self::settings::{BucketSettings, ObjectLockSettings, PublicAccessBlock};
