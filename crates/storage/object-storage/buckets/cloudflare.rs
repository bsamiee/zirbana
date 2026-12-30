use core::{future::ready, time::Duration};

use async_trait::async_trait;
use aws_sdk_s3::primitives::{DateTime, DateTimeFormat};
use aws_sdk_s3::types::{CorsRule, DefaultRetention, ObjectLockRetentionMode, ServerSideEncryption};
use futures::{StreamExt, TryFutureExt, TryStreamExt};
use reqwest::{Method, RequestBuilder};
use serde::{Deserialize, Serialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::http::pages;
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Location, Lookup, MutationBatch, Observation, Operation, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, present,
};

use super::access::Access;
use super::lifecycle::Lifecycle;
use super::retention::{ObjectLock, RetentionState};
use super::{Bucket, BucketChange, CONCURRENT_READS, ManagedRule, Reading, Setting, replace_managed, revise};
use crate::capabilities::Capabilities;
use crate::s3::{ObjectStorage, R2_DOMAIN, r2_account};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const SECONDS_PER_DAY: u64 = Duration::from_hours(24).as_secs();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNT]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, strum::Display, strum::EnumString)]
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
    api: Client,
    account: Account,
    jurisdiction: Jurisdiction,
}

impl Buckets {
    pub const CAPABILITIES: Capabilities = Capabilities { longest_retention_days: Some(36_500), ..ObjectStorage::R2 };

    pub async fn open(account: Account, jurisdiction: Jurisdiction, key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let id = account.id().await?;
        let host = match jurisdiction {
            Jurisdiction::Default => id.clone(),
            restricted => format!("{id}.{restricted}"),
        };
        let (storage, account) = (ObjectStorage::cloudflare(&format!("https://{host}{R2_DOMAIN}"), key), Account { id: Some(id), ..account });
        Ok(Self { storage, api: account.at(["r2", "buckets"]).await?, account, jurisdiction })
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
    condition: Value,
    #[serde(flatten)]
    others: Map<String, Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
enum LockCondition {
    Age {
        max_age_seconds: u64,
    },
    Date {
        date: String,
    },
    #[serde(other)]
    Indefinite,
}

impl LockRule {
    fn condition(&self) -> LockCondition { LockCondition::deserialize(&self.condition).unwrap_or(LockCondition::Indefinite) }

    fn days(&self) -> Option<u16> {
        match self.condition() {
            LockCondition::Age { max_age_seconds } => Some(u16::try_from(max_age_seconds / SECONDS_PER_DAY).unwrap_or(u16::MAX)),
            LockCondition::Date { .. } | LockCondition::Indefinite => None,
        }
    }

    fn is_active(&self, now: Option<DateTime>) -> bool {
        let is_over = match self.condition() {
            LockCondition::Date { date } => DateTime::from_str(&date, DateTimeFormat::DateTimeWithOffset).is_ok_and(|end| Some(end) <= now),
            LockCondition::Age { .. } | LockCondition::Indefinite => false,
        };
        self.enabled && self.prefix.is_empty() && !is_over
    }

    fn is_owned(&self) -> bool { ManagedRule::Retention.names(Some(&self.id)) && self.prefix.is_empty() && self.days().is_some() }
}

impl Locks {
    fn owned_days(&self) -> Option<u16> { self.rules.iter().find(|rule| rule.enabled && rule.is_owned())?.days() }

    fn object_lock(&self, now: Option<DateTime>) -> Option<ObjectLock> {
        let active = self.rules.iter().filter(|rule| rule.is_active(now)).map(|rule| (rule.is_owned(), rule.days()));
        let (is_owned, days) = active.max_by_key(|(is_owned, days)| (*is_owned, days.is_none(), *days))?;
        let mode = is_owned.then_some(ObjectLockRetentionMode::Governance);
        Some(ObjectLock { default_retention: days.map(|days| DefaultRetention::builder().set_mode(mode).days(days.into()).build()) })
    }

    fn merge(&self, days: Option<u16>) -> Result<Option<Self>, Refusal> {
        let is_taken = days.is_some() && self.rules.iter().any(|rule| ManagedRule::Retention.names(Some(&rule.id)) && !rule.is_owned());
        (!is_taken).ok_or(Refusal::State("its lock rule `retention` holds a part of it, until a date or without end. Rename that rule first"))?;
        let desired = days.map(|days| {
            let condition = json!(LockCondition::Age { max_age_seconds: u64::from(days) * SECONDS_PER_DAY });
            LockRule { id: ManagedRule::Retention.id().to_owned(), enabled: true, prefix: String::new(), condition, others: Map::new() }
        });
        Ok(replace_managed(&self.rules, LockRule::is_owned, desired, PartialEq::eq).map(|rules| Self { rules }))
    }
}

impl Setting<Buckets> for Locks {
    async fn read(store: &Buckets, bucket: &str) -> Result<Self, ProviderError> { store.read([bucket, "lock"]).await }

    async fn write(self, store: &Buckets, bucket: &str) -> Result<(), ProviderError> { store.put([bucket, "lock"], &self).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    async fn observe(&self, name: &str, native: impl Future<Output = Result<BucketRecord, ProviderError>>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        #[derive(Deserialize)]
        struct Custom {
            domains: Vec<Domain>,
        }
        let (managed, custom) = (self.read::<Domain>([name, "domains", "managed"]), self.read::<Custom>([name, "domains", "custom"]));
        let (lifecycle, cors) = (self.storage.setting::<Lifecycle>(name), self.storage.setting::<Vec<CorsRule>>(name));
        let (native, managed, custom, locks, lifecycle, cors) = futures::join!(native, managed, custom, Locks::read(self, name), lifecycle, cors);
        let Some(BucketRecord { creation_date, location, .. }) = present(native)? else { return Ok(None) };
        let served = custom.map(|custom| custom.domains.into_iter().find(|custom| custom.enabled));
        let access = served.and_then(|served| served.map_or_else(|| managed.map(|managed| Access::Switch(managed.enabled)), |served| Ok(Access::Served(served.name))));
        let retention = locks.as_ref().ok().and_then(Locks::owned_days);
        let observed = Bucket {
            access: access.into(),
            versioning: Reading::Unsupported,
            lifecycle: lifecycle.map(|lifecycle| lifecycle.rules),
            cors,
            object_lock: locks.map(|locks| locks.object_lock(self.storage.now())).into(),
            retention: Reading::Known(RetentionState::active(retention)),
            encryption: Reading::Known([ServerSideEncryption::Aes256.as_str().to_owned()].into()),
            ..
        };
        let location = Location { region: location.map(|location| location.to_ascii_lowercase()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, creation_date, None, true, observed) }))
    }

    async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => self.put([name, "domains", "managed"], &json!({ "enabled": is_public })).await,
            BucketChange::PutObjectLock { retention_days } => revise(self, name, |locks: &Locks| locks.merge(*retention_days)).await.map(drop),
            BucketChange::RetainVersions { .. } => Ok(()),
            BucketChange::Expire(_) | BucketChange::AllowOrigins(_) | BucketChange::PutVersioning(_) | BucketChange::IgnorePublicAcls => self.storage.change_bucket(name, change).await,
        }
    }

    fn request<'name>(&'name self, method: Method, names: impl IntoIterator<Item = &'name str>) -> Result<RequestBuilder, ProviderError> {
        Ok(self.api.request(method, names)?.header("cf-r2-jurisdiction", self.jurisdiction.to_string()))
    }

    async fn read<'name, T>(&'name self, names: impl IntoIterator<Item = &'name str>) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.api.read(self.request(Method::GET, names)?).await
    }

    async fn put<'name>(&'name self, names: impl IntoIterator<Item = &'name str>, body: &(impl Serialize + Sync)) -> Result<(), ProviderError> {
        self.api.write::<IgnoredAny>(self.request(Method::PUT, names)?.json(body)).await.map(drop)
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

    fn capabilities(&self) -> Capabilities { Self::CAPABILITIES }

    fn list(&self) -> Discovery<'_, Bucket> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<BucketRecord>,
        }
        let listed = pages(PROVIDER, None::<String>, async |cursor| {
            let request = self.request(Method::GET, [])?.query(&[("per_page", Some("1000")), ("cursor", cursor.as_deref())]);
            let (Listing { buckets }, next) = self.api.page(request).await?;
            Ok((buckets, Ok(next.map(Some))))
        });
        let observed = listed.map_ok(async |native: BucketRecord| self.observe(&native.name.clone(), ready(Ok(native))).await).try_buffered(CONCURRENT_READS);
        observed.try_filter_map(async |bucket| Ok(bucket)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.observe(name, self.read([name])).await,
            Lookup::Owner(owner) => Err(PROVIDER.refuse(format_args!("the bucket of {owner}"), Refusal::Unsupported("R2 records no owner on a bucket. Look it up by its name"))),
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        self.storage.require(name, spec.admitted(Self::CAPABILITIES))?;
        self.api.write::<IgnoredAny>(self.request(Method::POST, [])?.json(&json!({ "name": name }))).await.map(|_| Submission::new(name, None))
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let name = &bucket.identity.id;
        let changes = bucket.observed.desired_changes(name, spec, PROVIDER, Self::CAPABILITIES)?;
        let sending = changes.iter().map(|change| self.change_bucket(name, change).map_ok(|()| None)).collect::<Vec<_>>();
        MutationBatch::default().then_each(sending).await.map(|sent| sent.operation)
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        present(self.api.write::<IgnoredAny>(self.request(Method::DELETE, [bucket.identity.id.as_str()])?).await).map(|_| None)
    }
}
