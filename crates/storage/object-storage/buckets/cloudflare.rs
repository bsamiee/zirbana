use core::fmt;

use async_trait::async_trait;
use aws_sdk_s3::primitives::{DateTime, DateTimeFormat};
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockRetentionMode};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use reqwest::{Method, RequestBuilder};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier};

use super::access::Access;
use super::retention::enabled;
use super::{Bucket, BucketChange, BucketSpec, CONCURRENT_READS, Retained, is_made};
use crate::client::{AccessKey, ObjectStorage, settled};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const RULE: &str = "retention";

const DAY: u64 = 86_400;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Jurisdiction {
    #[default]
    Default,
    Eu,
    Us,
    Fedramp,
    FedrampHigh,
}

impl fmt::Display for Jurisdiction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { self.serialize(formatter) }
}

#[derive(Debug, Clone)]
pub struct Buckets {
    pub storage: ObjectStorage,
    client: Client,
    account: String,
    jurisdiction: Jurisdiction,
}

impl Buckets {
    #[must_use]
    pub fn new(client: Client, account: String, jurisdiction: Jurisdiction, key: AccessKey<'_>) -> Self {
        let host = match jurisdiction {
            Jurisdiction::Default => account.clone(),
            restricted => format!("{account}.{restricted}"),
        };
        Self { storage: ObjectStorage::cloudflare(&format!("https://{host}.r2.cloudflarestorage.com"), key), client, account, jurisdiction }
    }
}

#[derive(Deserialize)]
struct Domain {
    #[serde(rename = "domain")]
    name: String,
    enabled: bool,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct Locks {
    #[serde(default)]
    rules: Vec<LockRule>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct LockRule {
    id: String,
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prefix: Option<String>,
    condition: Value,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl LockRule {
    fn days(&self) -> Option<u32> { self.condition.get("maxAgeSeconds").and_then(Value::as_u64).and_then(|seconds| u32::try_from(seconds / DAY).ok()) }

    fn covers_bucket(&self) -> bool { self.prefix.as_deref().is_none_or(str::is_empty) }

    fn is_owned(&self) -> bool { self.id == RULE && self.covers_bucket() && self.days().is_some() }

    fn holds_bucket(&self, now: Option<DateTime>) -> bool {
        let end = self.condition.get("date").and_then(Value::as_str).and_then(|date| DateTime::from_str(date, DateTimeFormat::DateTimeWithOffset).ok());
        self.enabled && self.covers_bucket() && end.is_none_or(|end| Some(end) > now)
    }
}

impl Locks {
    fn retained_days(&self) -> Option<u32> { self.rules.iter().find(|rule| rule.enabled && rule.is_owned())?.days() }

    fn configuration(&self, now: Option<DateTime>) -> Option<ObjectLockConfiguration> {
        let holding = self.rules.iter().filter(|rule| rule.holds_bucket(now));
        let held = holding.max_by_key(|rule| (rule.is_owned(), rule.days().is_none(), rule.days()))?;
        let mode = held.is_owned().then_some(ObjectLockRetentionMode::Governance);
        let days = held.days().and_then(|days| i32::try_from(days).ok());
        Some(enabled(days.map(|days| DefaultRetention::builder().set_mode(mode).days(days).build())))
    }

    fn merged(&self, name: &str, days: Option<u32>) -> Result<Option<Self>, ProviderError> {
        let (owned, others) = self.rules.iter().partition::<Vec<_>, _>(|rule| rule.is_owned());
        let is_taken = days.is_some() && others.iter().any(|rule| rule.id == RULE);
        (!is_taken).ok_or_else(|| PROVIDER.refuse(name, Refusal::State("its lock rule `retention` holds a part of it, until a date or without end. Rename that rule first")))?;
        let is_settled = owned.iter().map(|rule| (rule.enabled, rule.days())).eq(days.map(|days| (true, Some(days))));
        let stated = days.map(|days| LockRule {
            id: RULE.to_owned(),
            enabled: true,
            prefix: Some(String::new()),
            condition: json!({ "type": "Age", "maxAgeSeconds": u64::from(days) * DAY }),
            others: Map::new(),
        });
        Ok((!is_settled).then(|| Self { rules: others.into_iter().cloned().chain(stated).collect() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    async fn bucket(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        #[derive(Deserialize)]
        struct Native {
            creation_date: String,
            location: Option<String>,
        }
        let domains = async {
            let (managed, custom) = futures::join!(self.read::<Domain>([name, "domains", "managed"]), self.serving_domain(name));
            Ok(Access::Switch(managed?.enabled || custom?.is_some()))
        };
        let settings = futures::future::join4(domains, self.read::<Locks>([name, "lock"]), self.storage.lifecycle(name), self.storage.encryption(name));
        let (native, (access, locks, lifecycle, encryption)) = futures::join!(self.read::<Native>([name]), settings);
        let Native { creation_date, location } = match native {
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => return Ok(None),
            native => native?,
        };
        let versioning = Err(PROVIDER.refuse(name, Refusal::Unsupported("R2 keeps one version of each object")));
        let days = locks.as_ref().ok().and_then(Locks::retained_days);
        let object_lock = locks.map(|locks| locks.configuration(self.storage.now()));
        let observed = Bucket { access, versioning, lifecycle, object_lock, retained: Ok(Retained { default_days: days, days, ..Retained::default() }), encryption, .. };
        let location = Location { region: location.map(|location| location.to_ascii_lowercase()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, creation_date, None, true, observed) }))
    }

    async fn serving_domain(&self, name: &str) -> Result<Option<String>, ProviderError> {
        #[derive(Deserialize)]
        struct Custom {
            domains: Vec<Domain>,
        }
        let Custom { domains } = self.read([name, "domains", "custom"]).await?;
        Ok(domains.into_iter().find(|custom| custom.enabled).map(|custom| custom.name))
    }

    async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => {
                self.put([name, "domains", "managed"], &json!({ "enabled": is_public })).await?;
                match self.serving_domain(name).await? {
                    Some(domain) if !is_public => Err(PROVIDER.refuse(format_args!("{name} at {domain}"), Refusal::State("the custom domain still serves it to everyone. Disable the domain first"))),
                    _ => Ok(()),
                }
            }
            BucketChange::PutObjectLock { retention_days } => {
                let write = async |stated: Locks| self.put([name, "lock"], &stated).await;
                settled(async || self.read([name, "lock"]).await, |held: &Locks| held.merged(name, *retention_days), write).await
            }
            BucketChange::RetainVersions { .. } => Ok(()),
            BucketChange::Expire { .. } | BucketChange::PutVersioning(_) => self.storage.change_bucket(name, change).await,
        }
    }

    fn request<'name>(&'name self, method: Method, names: impl IntoIterator<Item = &'name str>) -> Result<RequestBuilder, ProviderError> {
        let path = ["accounts", &self.account, "r2", "buckets"].into_iter().chain(names);
        Ok(self.client.request(method, path)?.header("cf-r2-jurisdiction", self.jurisdiction.to_string()))
    }

    async fn read<'name, T>(&'name self, names: impl IntoIterator<Item = &'name str>) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.client.read(self.request(Method::GET, names)?).await
    }

    async fn put<'name>(&'name self, names: impl IntoIterator<Item = &'name str>, body: &(impl Serialize + Sync)) -> Result<(), ProviderError> {
        self.write(self.request(Method::PUT, names)?.json(body)).await
    }

    async fn write(&self, request: RequestBuilder) -> Result<(), ProviderError> {
        match self.client.read::<IgnoredAny>(request).await {
            Err(refused) if refused.status() == Some(StatusCode::CONFLICT) => Err(refused),
            answer => answer.map(drop).map_err(ProviderError::mutation),
        }
    }
}

#[async_trait]
impl Scope for Buckets {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.storage.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Bucket> for Buckets {
    fn list(&self) -> Discovery<'_, Bucket> {
        #[derive(Deserialize)]
        struct Page {
            result: Listing,
            result_info: Next,
        }
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Listed>,
        }
        #[derive(Deserialize)]
        struct Listed {
            name: String,
        }
        #[derive(Deserialize)]
        struct Next {
            cursor: Option<String>,
        }
        let listed = pages(PROVIDER, None::<String>, async |cursor| {
            let request = self.request(Method::GET, [])?.query(&[("per_page", Some("1000")), ("cursor", cursor.as_deref())]);
            let Page { result, result_info } = self.client.send(request).await?.decode()?;
            Ok((result.buckets, Ok(result_info.cursor.map(Some))))
        });
        let buckets = listed.map_ok(|buckets| stream::iter(buckets).map(async |Listed { name }| self.bucket(&name).await).buffered(CONCURRENT_READS));
        buckets.try_flatten().try_filter_map(async |found| Ok(found)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.bucket(name).await,
            Lookup::Owner(owner) => Err(PROVIDER.refuse(format_args!("the bucket of {owner}"), Refusal::Unsupported("R2 records no owner on a bucket. Look it up by its name"))),
        }
    }

    async fn recover(&self, (name, _): &(&str, BucketSpec), _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.bucket(name).await }

    async fn create(&self, (name, _): (&str, BucketSpec), owner: Uuid) -> Result<Submission, ProviderError> {
        if !is_made(self, name, owner).await? {
            self.write(self.request(Method::POST, [])?.json(&json!({ "name": name }))).await?;
        }
        Ok(Submission::new(name, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        for change in found.observed.required(&found.identity.id, *spec, PROVIDER)? {
            self.change_bucket(&found.identity.id, &change).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.write(self.request(Method::DELETE, [found.identity.id.as_str()])?).await {
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            answer => answer.map(|()| None),
        }
    }
}
