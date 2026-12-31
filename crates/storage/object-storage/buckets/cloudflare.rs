use core::{future::ready, iter};

use async_trait::async_trait;
use aws_sdk_s3::types::{CorsRule, DefaultRetention, ObjectLockRetentionMode, ServerSideEncryption};
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Location, Lookup, Mutations, Observation, Operation, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, http,
    present,
};

use super::access::Access;
use super::changes::{Change, Setting};
use super::retention::{ObjectLock, RetentionState, SECONDS_PER_DAY};
use super::rules::{Lifecycle, ManagedRule, replace_managed};
use super::{Bucket, Document, Reading, planned, revise};
use crate::capabilities::Capabilities;
use crate::endpoint::Endpoint;
use crate::s3::{ObjectStorage, R2_DOMAIN, r2_account};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNT]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, strum::Display, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[non_exhaustive]
pub enum Jurisdiction {
    #[default]
    Default,
    Eu,
    Us,
    Fedramp,
    FedrampHigh,
}

#[derive(Debug, Clone)]
pub struct Buckets {
    pub storage: ObjectStorage,
    api: http::Client,
    account: Account,
}

impl Buckets {
    pub async fn open(account: Account, jurisdiction: Jurisdiction, key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let id = account.id().await?;
        let host = match jurisdiction {
            Jurisdiction::Default => id.clone(),
            restricted => format!("{id}.{restricted}"),
        };
        let storage = Endpoint::new(&format!("https://{host}{R2_DOMAIN}"), Endpoint::AUTOMATIC_REGION).open(key);
        let account = Account { id: Some(id), ..account };
        let scope = (HeaderName::from_static("cf-r2-jurisdiction"), HeaderValue::from_static(jurisdiction.into()));
        Ok(Self { storage, api: account.at(["r2", "buckets"]).await?.with_headers(iter::once(scope).collect()), account })
    }

    pub async fn at(client: Client, endpoint: &str, key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let location = r2_account(endpoint).and_then(|(account, jurisdiction)| Some((account, jurisdiction.map_or(Ok(Jurisdiction::Default), |name| name.parse()).ok()?)));
        let (account, jurisdiction) =
            location.ok_or_else(|| PROVIDER.refuse(endpoint, Refusal::Invalid("an R2 endpoint is `https://<account>.r2.cloudflarestorage.com`, with the jurisdiction after the account")))?;
        Self::open(Account { client, id: Some(account) }, jurisdiction, key).await
    }
}

// --- [BUCKET]

#[derive(Deserialize)]
struct BucketRecord {
    name: String,
    creation_date: String,
    location: Option<String>,
}

#[derive(Deserialize)]
struct Domain {
    #[serde(rename = "domain")]
    name: String,
    enabled: bool,
}

// --- [LOCKS]

#[derive(PartialEq, Deserialize, Serialize)]
struct Locks {
    #[serde(default)]
    rules: Vec<LockRule>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct LockRule {
    id: String,
    enabled: bool,
    #[serde(default)]
    prefix: String,
    condition: LockCondition,
    #[serde(flatten)]
    others: Map<String, Value>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
enum LockCondition {
    Age {
        max_age_seconds: u64,
    },
    Date {
        date: Timestamp,
    },
    #[serde(untagged)]
    Other(Value),
}

impl LockRule {
    fn days(&self) -> Option<u16> {
        match self.condition {
            LockCondition::Age { max_age_seconds } => Some(u16::try_from(max_age_seconds / SECONDS_PER_DAY).unwrap_or(u16::MAX)),
            LockCondition::Date { .. } | LockCondition::Other(_) => None,
        }
    }

    fn is_owned(&self) -> bool { ManagedRule::Retention.names(Some(&self.id)) && self.prefix.is_empty() && self.days().is_some() }
}

impl Locks {
    fn object_lock(&self, now: Timestamp) -> Option<ObjectLock> {
        let active = self.rules.iter().filter(|rule| rule.enabled && rule.prefix.is_empty() && !matches!(rule.condition, LockCondition::Date { date } if date <= now));
        let (is_owned, days) = active.map(|rule| (rule.is_owned(), rule.days())).max_by_key(|(is_owned, days)| (*is_owned, days.is_none(), *days))?;
        let mode = is_owned.then_some(ObjectLockRetentionMode::Governance);
        Some(ObjectLock { default_retention: days.map(|days| DefaultRetention::builder().set_mode(mode).days(days.into()).build()) })
    }

    fn merge(&self, days: Option<u16>) -> Result<Option<Self>, Refusal> {
        let is_taken = days.is_some() && self.rules.iter().any(|rule| ManagedRule::Retention.names(Some(&rule.id)) && !rule.is_owned());
        (!is_taken).ok_or(Refusal::State("its lock rule `retention` holds a part of it, until a date or without end. Rename that rule first"))?;
        let desired = days.map(|days| LockRule {
            id: ManagedRule::Retention.id().to_owned(),
            enabled: true,
            prefix: String::new(),
            condition: LockCondition::Age { max_age_seconds: u64::from(days) * SECONDS_PER_DAY },
            others: Map::new(),
        });
        Ok(replace_managed(&self.rules, LockRule::is_owned, desired, PartialEq::eq).map(|rules| Self { rules }))
    }
}

impl Document<Buckets> for Locks {
    async fn read(store: &Buckets, bucket: &str) -> Result<Self, ProviderError> { store.api.get([bucket, "lock"], &[]).await }

    async fn write(self, store: &Buckets, bucket: &str) -> Result<(), ProviderError> { store.api.submit(Method::PUT, [bucket, "lock"], Some(&self)).await.map(drop) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    async fn observe(&self, name: &str, native: impl Future<Output = Result<BucketRecord, ProviderError>>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        #[derive(Deserialize)]
        struct Custom {
            domains: Vec<Domain>,
        }
        let (managed, custom) = (self.api.get::<Domain>([name, "domains", "managed"], &[]), self.api.get::<Custom>([name, "domains", "custom"], &[]));
        let (lifecycle, cors) = (Lifecycle::read(&self.storage, name), Vec::<CorsRule>::read(&self.storage, name));
        let (native, managed, custom, locks, lifecycle, cors) = futures::join!(native, managed, custom, Locks::read(self, name), lifecycle, cors);
        let Some(BucketRecord { creation_date, location, .. }) = present(native)? else { return Ok(None) };
        let served = custom.map(|custom| custom.domains.into_iter().find(|custom| custom.enabled));
        let access = served.and_then(|served| served.map_or_else(|| managed.map(|managed| Access::Switch(managed.enabled)), |served| Ok(Access::Served(served.name))));
        let owned = locks.as_ref().ok().and_then(|locks| locks.rules.iter().find(|rule| rule.enabled && rule.is_owned())?.days());
        let observed = Bucket {
            access: access.into(),
            versioning: Reading::Unsupported,
            lifecycle: lifecycle.into(),
            cors: cors.into(),
            object_lock: locks.map(|locks| locks.object_lock(Timestamp::now())).into(),
            retention: Reading::Known(RetentionState::active(owned)),
            encryption: Reading::Known([ServerSideEncryption::Aes256.as_str().to_owned()].into()),
            ..
        };
        let location = Location { region: location.map(|location| location.to_ascii_lowercase()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, creation_date, None, Condition::Ready, observed) }))
    }

    async fn change_bucket(&self, name: &str, change: &Change) -> Result<(), ProviderError> {
        match &change.setting {
            Setting::Public(is_public) => self.api.submit(Method::PUT, [name, "domains", "managed"], Some(&json!({ "enabled": is_public }))).await.map(drop),
            Setting::Retention(days) => revise(self, name, |locks: &Locks| locks.merge(*days)).await.map(drop),
            Setting::RetainedVersions(_) => Ok(()),
            Setting::Expiration(_) | Setting::Origins(_) | Setting::Versioning(_) | Setting::IgnoredAcls => self.storage.change_bucket(name, change).await,
        }
    }
}

#[async_trait]
impl Scope for Buckets {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.account.account().await }
}

#[async_trait]
impl Supplier<Bucket> for Buckets {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { Capabilities { longest_retention_days: Some(36_500), ..Capabilities::of(PROVIDER) } }

    fn list(&self) -> Discovery<'_, Bucket> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<BucketRecord>,
        }
        let listed = self.api.pages([], [("per_page", "1000")], |Listing { buckets }| buckets);
        let observed = listed.map_ok(async |native: BucketRecord| self.observe(&native.name.clone(), ready(Ok(native))).await).try_buffered(self.limits().concurrency.get());
        observed.try_filter_map(async |bucket| Ok(bucket)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.observe(name, self.api.get([name], &[])).await,
            Lookup::Owner(owner) => Err(PROVIDER.refuse(format_args!("the bucket of {owner}"), Refusal::Unsupported("R2 records no owner on a bucket. Look it up by its name"))),
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    fn check(&self, (name, spec): &<Bucket as Resource>::Request<'_>) -> Result<(), ProviderError> { self.storage.require(name, spec.admitted(self.capabilities())) }

    async fn create(&self, (name, _): <Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        self.api.submit(Method::POST, [], Some(&json!({ "name": name }))).await.map(|operation| Submission::new(name, operation))
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let changes = planned(self, bucket, spec)?;
        Mutations::new().then_each(changes.iter().map(|change| self.change_bucket(&bucket.identity.id, change))).await
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Operation, ProviderError> { self.api.delete([bucket.identity.id.as_str()]).await }
}
