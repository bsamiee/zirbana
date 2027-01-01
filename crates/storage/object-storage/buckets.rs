use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::operation::head_bucket::HeadBucketError;
use aws_sdk_s3::types::{
    self, BucketLocationConstraint, BucketVersioningStatus, CorsRule, CreateBucketConfiguration, Delete, ObjectIdentifier, ObjectOwnership, Tag, Tagging, VersioningConfiguration,
};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::policies::Policy;
use zirbana_accounts::aws_sdk::{self, SafeMutationRetries, read_error, write_error};
use zirbana_accounts::{
    Answer, Comparison, Condition, Discovery, Guarantees, Idempotency, Identity, Limits, Location, Mutations, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource,
    Scope, Status, Submission, Supplier, present,
};

use self::access::{PublicAccess, merge_block, merge_public_read};
use self::changes::Setting;
use self::retention::Retention;
use self::rules::{Lifecycle, merge_browser_rule};
use crate::capabilities::{Capabilities, Versioning};
use crate::endpoint::{Endpoint, REGION};
use crate::objects::{Object, unique_version, write_objects};
use crate::s3::ObjectStorage;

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

trait Document<Store>: PartialEq + Sized {
    fn read(store: &Store, bucket: &str) -> impl Future<Output = Result<Self, ProviderError>> + Send;
    fn write(self, store: &Store, bucket: &str) -> impl Future<Output = Result<(), ProviderError>> + Send;
}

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

    fn retention_days(&self, capabilities: Capabilities) -> Result<Option<u16>, Refusal> {
        match (self.versions, capabilities.versioning) {
            (Versions::Unchanged, _) => Ok(None),
            (Versions::Locked, _) => capabilities.require_retention().map(|longest| Some(self.expiration_days.map_or(longest, |days| days.get().min(longest)))),
            (Versions::Suspended, Versioning::Always) => Err(Refusal::Unsupported("the store keeps the versions of every bucket")),
            (Versions::Enabled | Versions::Suspended, _) => capabilities.require_versions().map(|()| None),
        }
    }
}

#[derive(Debug, schemars::JsonSchema)]
#[schemars(with = "BucketSettings<'static>")]
pub struct Bucket {
    pub(crate) access: Result<PublicAccess, ProviderError> = Ok(PublicAccess::Switch(false)),
    pub(crate) public_access_block: Result<BTreeSet<PublicAccessBlock>, ProviderError> = Ok(BTreeSet::new()),
    pub(crate) versioning: Result<Option<BucketVersioningStatus>, ProviderError> = Ok(None),
    pub(crate) lifecycle: Result<Lifecycle, ProviderError> = Ok(Lifecycle { rules: Vec::new(), smallest_transition: None }),
    pub(crate) cors: Result<Vec<CorsRule>, ProviderError> = Ok(Vec::new()),
    pub(crate) retention: Result<Retention, ProviderError> = Ok(Retention::NONE),
    pub(crate) encryption: Result<BTreeSet<String>, ProviderError> = Ok(BTreeSet::new()),
}

impl Resource for Bucket {
    type Change<'input> = BucketSpec;
    type Request<'input> = (&'input str, &'input BucketSpec);
    type Capabilities = Capabilities;

    const KIND: &'static str = "bucket";

    fn name<'input>((name, _): &Self::Request<'input>) -> Option<&'input str> { Some(name) }

    fn review((name, spec): &Self::Request<'_>, provider: Provider, capabilities: Capabilities) -> Result<(), ProviderError> {
        spec.retention_days(capabilities).map(drop).map_err(|refusal| provider.refuse(name, refusal))
    }

    fn completion<'input>((_, spec): &Self::Request<'input>) -> Option<Self::Change<'input>> { Some((*spec).clone()) }

    fn compare(bucket: &Observation<Self>, change: &BucketSpec, capabilities: Capabilities) -> Comparison {
        match bucket.observed.changes(&bucket.identity.id, Some(change), capabilities) {
            Ok(changes) => Comparison { differences: changes.into_iter().map(|change| change.difference).collect(), ..Comparison::default() },
            Err(refusal) => Comparison { refusal: Some(refusal), ..Comparison::default() },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVISIONS]

async fn revise<Store: Scope, T: Document<Store>>(store: &Store, bucket: &str, merged: impl Fn(&T) -> Result<Option<T>, Refusal>) -> Result<(), ProviderError> {
    let merged = |current: &T| merged(current).map_err(|refusal| store.provider().refuse(bucket, refusal));
    let first = T::read(store, bucket).await?;
    let Some(desired) = merged(&first)? else { return Ok(()) };
    let written = desired.write(store, bucket).await;
    match T::read(store, bucket).await.and_then(|current| Ok((merged(&current)?, current))) {
        Ok((None, _)) => Ok(()),
        Ok((Some(_), current)) if current == first => written,
        Ok((Some(again), _)) => again.write(store, bucket).await,
        Err(unread) => written.and(Err(unread.unconfirmed())),
    }
}

fn planned(supplier: &dyn Supplier<Bucket>, Observation { identity: Identity { id, .. }, observed, .. }: &Observation<Bucket>, spec: &BucketSpec) -> Result<Vec<Change>, ProviderError> {
    observed.changes(id, Some(spec), supplier.capabilities()).map_err(|refusal| supplier.provider().refuse(id, refusal))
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

fn marked(current: BTreeMap<String, String>, changes: &[(String, Option<String>)]) -> BTreeMap<String, String> {
    let marks = current.into_iter().map(|(key, mark)| (key, Some(mark))).chain(changes.iter().cloned()).collect::<BTreeMap<_, _>>();
    marks.into_iter().filter_map(|(key, mark)| Some((key, mark?))).collect()
}

impl ObjectStorage {
    async fn tag(&self, bucket: &str, changes: &[(String, Option<String>)]) -> Result<(), ProviderError> {
        revise(self, bucket, |current: &BTreeMap<String, String>| Ok(Some(marked(current.clone(), changes)).filter(|next| next != current))).await
    }
}

// --- [BUCKETS]

impl ObjectStorage {
    pub async fn bucket_names(&self) -> Result<BTreeSet<String>, ProviderError> {
        self.list_buckets(None).await?.into_iter().map(|bucket| bucket.name.filter(|name| !name.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider, "a listed bucket"))).collect()
    }

    pub async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let Some(storage) = self.locate_bucket(name).await? else { return Ok(None) };
        let reading = async {
            futures::join!(
                Policy::read(&storage, name),
                BTreeSet::<PublicAccessBlock>::read(&storage, name),
                storage.versioning(name),
                Lifecycle::read(&storage, name),
                Vec::<CorsRule>::read(&storage, name),
                ObjectLock::read(&storage, name),
                BTreeMap::<String, String>::read(&storage, name),
                storage.encryption(name),
            )
        };
        let (policy, public_access_block, versioning, lifecycle, cors, lock, marks, encryption) = Box::pin(reading).await;
        let owner = marks.as_ref().ok().and_then(Owner::among);
        let retention = lock.and_then(|lock| Retention::read(self.provider, lock, &marks?));
        let observed = Bucket { access: policy.map(PublicAccess::Policy), public_access_block, versioning, lifecycle, cors, retention, encryption };
        Ok(Some(Observation { name: Some(name.to_owned()), location: storage.location, ..Observation::new(name, name, owner, Condition::Ready, observed) }))
    }

    pub(crate) async fn change_bucket(&self, name: &str, change: &Change) -> Result<(), ProviderError> {
        match &change.setting {
            Setting::PublicAccessBlock(public) => revise(self, name, |block: &BTreeSet<PublicAccessBlock>| Ok(merge_block(block, *public))).await,
            Setting::Public(public) => revise(self, name, |policy: &Policy| merge_public_read(policy, name, *public)).await,
            Setting::Expiration(expiration) => revise(self, name, |lifecycle: &Lifecycle| expiration.merge(lifecycle)).await,
            Setting::Origins(origins) => revise(self, name, |rules: &Vec<CorsRule>| merge_browser_rule(rules, origins)).await,
            Setting::Retention(days) => self.set_retention(name, *days).await,
            Setting::Versioning(status) => {
                let versioning = VersioningConfiguration::builder().status(status.clone()).build();
                self.write(self.s3.put_bucket_versioning().bucket(name).versioning_configuration(versioning).send()).await
            }
        }
    }

    pub(crate) async fn versioning(&self, name: &str) -> Result<Option<BucketVersioningStatus>, ProviderError> {
        self.s3.get_bucket_versioning().bucket(name).send().await.map(|answer| answer.status).map_err(read_error(self.provider))
    }

    async fn locate_bucket(&self, name: &str) -> Result<Option<Self>, ProviderError> {
        match self.s3.head_bucket().bucket(name).send().await {
            Ok(head) => Ok(Some(Self { location: Location { region: head.bucket_region.or_else(|| self.location.region.clone()), zone: None }, ..self.clone() })),
            Err(error) if error.as_service_error().is_some_and(HeadBucketError::is_not_found) => Ok(None),
            Err(error)
                if let Some(region) = error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).map(str::to_owned)
                    && self.s3.config().region().is_none_or(|current| current.as_ref() != region.as_str()) =>
                Box::pin(self.at(Some(&region)).locate_bucket(name)).await,
            Err(error) => Err(ProviderError::unread(format_args!("bucket {name}, which is answered alike when it is missing and when it is denied,"))(read_error(self.provider)(error))),
        }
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
        let bucket = self.at(native.bucket_region()).bucket(native.name().unwrap_or_default()).await?;
        let created = native.creation_date.filter(|_| self.provider != Provider::Aws).map(|created| created.to_string());
        Ok(bucket.map(|bucket| Observation { identity: Identity { immutable: created.unwrap_or(bucket.identity.immutable), ..bucket.identity }, ..bucket }))
    }
}

// --- [DELETION]

impl ObjectStorage {
    pub async fn delete_bucket(&self, name: &str) -> Result<(), ProviderError> { present(self.write(self.s3.delete_bucket().bucket(name).send()).await).map(drop) }

    pub async fn empty(&self, bucket: &str) -> Result<(), ProviderError> {
        const LARGEST_BATCH: usize = 1_000;
        let (concurrency, largest_listing) = (self.limits.concurrency, self.limits.concurrency.get().saturating_mul(LARGEST_BATCH));
        if self.locate_bucket(bucket).await?.is_none() {
            return Ok(());
        }
        let unaborted = self.abort_uploads(bucket, "", |_, _| true).await?;
        unaborted.into_iter().next().map_or(Ok(()), Err)?;
        let Capabilities { batched_deletes, conditional_deletes, longest_retention_days, .. } = self.capabilities;
        let is_versioned = self.capabilities.keeps_versions() && !matches!(self.versioning(bucket).await, Ok(None));
        let guarded = |(mut object, _): (ObjectIdentifier, bool)| {
            let is_guarded = conditional_deletes.is_requested() && unique_version(object.version_id()).is_none();
            object.e_tag = object.e_tag.filter(|_| is_guarded);
            object
        };
        loop {
            let listed = self.list_entries(bucket, is_versioned).map_ok(guarded).take(largest_listing).try_collect::<Vec<_>>().await?;
            let is_last = listed.len() < largest_listing;
            let (batched, single): (Vec<_>, Vec<_>) = listed.into_iter().partition(|object| batched_deletes && (object.version_id.is_none() || object.e_tag.is_none()));
            write_objects(batched.chunks(LARGEST_BATCH).map(|batch| self.delete_batch(bucket, batch)), concurrency).await?;
            let deleting = single.into_iter().map(async |ObjectIdentifier { key, version_id, e_tag, .. }| {
                let object = Object { version: version_id.as_deref(), ..self.object(bucket, &key) };
                object.delete_with(|request| request.set_if_match(e_tag).set_bypass_governance_retention(longest_retention_days.map(|_| true))).await
            });
            write_objects(deleting, concurrency).await?;
            if is_last {
                break Ok(());
            }
        }
    }

    async fn delete_batch(&self, bucket: &str, batch: &[ObjectIdentifier]) -> Result<(), ProviderError> {
        let delete = Delete::builder().set_objects(Some(batch.to_vec())).quiet(true).build().map_err(|_| self.provider.refuse(bucket, UNREPRESENTABLE))?;
        let request = self.s3.delete_objects().bucket(bucket).delete(delete).set_bypass_governance_retention(self.capabilities.longest_retention_days.map(|_| true));
        let answer = request.send().await.map_err(write_error(self.provider))?;
        let mut failures = answer.errors.unwrap_or_default().into_iter().map(|error| (error.code().and_then(aws_sdk::status).unwrap_or_default(), error));
        failures.find(|(status, _)| *status != Status::Absent).map_or(Ok(()), |(status, error)| {
            let reason = format!("{}: {}", error.key().unwrap_or_default(), error.message().or(error.code()).unwrap_or("the store gave no reason"));
            Err(Answer::from(status).error(self.provider, format!("empty {bucket}"), reason))
        })
    }
}

// --- [SUPPLIERS]

#[async_trait]
impl Scope for ObjectStorage {
    fn provider(&self) -> Provider { self.provider }
    fn location(&self) -> &Location { &self.location }
    fn limits(&self) -> Limits { self.limits }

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

    async fn find_by_id(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        if self.provider == Provider::Aws {
            return self.bucket(name).await;
        }
        match self.list_buckets(Some(name)).await?.into_iter().find(|native| native.name() == Some(name)) {
            Some(native) => self.read_listed(native).await,
            None => Ok(None),
        }
    }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.locate_bucket(name).await?.is_none().ok_or_else(|| self.provider.refuse(name, Refusal::State("the account already has a bucket with the name")))?;
        let is_marked = self.guarantees().ownership == Ownership::Writable;
        let mark = is_marked.then(|| Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).transpose().map_err(|_| self.provider.refuse(name, UNREPRESENTABLE))?;
        let region = self.s3.config().region().map(AsRef::as_ref).filter(|region| !matches!(*region, Endpoint::AUTOMATIC_REGION | REGION));
        let configuration = CreateBucketConfiguration::builder().set_location_constraint(region.map(BucketLocationConstraint::from)).set_tags(mark.map(|mark| vec![mark])).build();
        let request = self.s3.create_bucket().bucket(name).create_bucket_configuration(configuration);
        let request = request.set_object_lock_enabled_for_bucket((spec.versions == Versions::Locked).then_some(true));
        let once = request.set_object_ownership(is_marked.then_some(ObjectOwnership::BucketOwnerEnforced)).customize().config_override(Builder::new().retry_classifier(SafeMutationRetries));
        once.send().await.map(|_| Submission::new(name, ())).map_err(write_error(self.provider))
    }

    async fn mark(&self, bucket: &Observation<Bucket>, owner: Uuid) -> Result<Operation, ProviderError> {
        self.at(bucket.location.region.as_deref()).tag(&bucket.identity.id, &[(Owner::KEY.to_owned(), Some(owner.to_string()))]).await.map(Operation::from)
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (changes, storage) = (planned(self, bucket, spec)?, self.at(bucket.location.region.as_deref()));
        Mutations::new().then_each(changes.iter().map(|change| storage.change_bucket(&bucket.identity.id, change))).await
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Operation, ProviderError> {
        self.at(bucket.location.region.as_deref()).delete_bucket(&bucket.identity.id).await.map(Operation::from)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::access::PublicAccessBlock;
pub use self::changes::Change;
pub use self::retention::ObjectLock;
pub use self::settings::BucketSettings;
