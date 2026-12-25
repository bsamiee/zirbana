use core::fmt;
use core::future::ready;

use async_trait::async_trait;
use aws_sdk_s3::primitives::{DateTime, DateTimeFormat};
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockRetentionMode, ServerSideEncryption};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, RequestBuilder, Url};
use serde::de::{DeserializeOwned, IgnoredAny, IntoDeserializer, value};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, present};

use super::access::Access;
use super::retention::enabled;
use super::{Bucket, BucketChange, CONCURRENT_READS, Retained, in_turn};
use crate::client::{ObjectStorage, settled};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const HOST: &str = ".r2.cloudflarestorage.com";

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
    api: Client,
    account: Account,
    jurisdiction: Jurisdiction,
}

impl Buckets {
    pub async fn open(account: Account, jurisdiction: Jurisdiction, key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let id = account.id().await?;
        let host = match jurisdiction {
            Jurisdiction::Default => id.clone(),
            restricted => format!("{id}.{restricted}"),
        };
        let (storage, account) = (ObjectStorage::cloudflare(&format!("https://{host}{HOST}"), key), Account { id: Some(id), ..account });
        Ok(Self { storage, api: account.at(["r2", "buckets"]).await?, account, jurisdiction })
    }

    pub async fn at(client: Client, endpoint: &str, key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let host = Url::parse(endpoint).ok().and_then(|url| url.host_str()?.strip_suffix(HOST).map(str::to_owned));
        let named = host.and_then(|host| match host.split_once('.') {
            None => Some((host, Jurisdiction::Default)),
            Some((account, restricted)) => Some((account.to_owned(), Jurisdiction::deserialize(IntoDeserializer::<value::Error>::into_deserializer(restricted)).ok()?)),
        });
        let (account, jurisdiction) =
            named.ok_or_else(|| PROVIDER.refuse(endpoint, Refusal::Invalid("an R2 endpoint is `https://<account>.r2.cloudflarestorage.com`, with the jurisdiction after the account")))?;
        Self::open(Account { client, id: Some(account) }, jurisdiction, key).await
    }
}

#[derive(Deserialize)]
struct Native {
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

impl LockRule {
    fn retaining(days: u32) -> Self {
        let condition = json!({ "type": "Age", "maxAgeSeconds": u64::from(days) * DAY });
        Self { id: RULE.to_owned(), enabled: true, prefix: String::new(), condition, others: Map::new() }
    }

    fn days(&self) -> Option<u32> { self.condition.get("maxAgeSeconds").and_then(Value::as_u64).and_then(|seconds| u32::try_from(seconds / DAY).ok()) }

    fn is_owned(&self) -> bool { self.id == RULE && self.prefix.is_empty() && self.days().is_some() }

    fn holds_bucket(&self, now: Option<DateTime>) -> bool {
        let end = self.condition.get("date").and_then(Value::as_str).and_then(|date| DateTime::from_str(date, DateTimeFormat::DateTimeWithOffset).ok());
        self.enabled && self.prefix.is_empty() && end.is_none_or(|end| Some(end) > now)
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
        let (owned, others): (Vec<_>, Vec<_>) = self.rules.iter().cloned().partition(LockRule::is_owned);
        let is_taken = days.is_some() && others.iter().any(|rule| rule.id == RULE);
        (!is_taken).ok_or_else(|| PROVIDER.refuse(name, Refusal::State("its lock rule `retention` holds a part of it, until a date or without end. Rename that rule first")))?;
        let stated = days.map(LockRule::retaining).into_iter().collect::<Vec<_>>();
        Ok((owned != stated).then(|| Self { rules: [others, stated].concat() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    async fn observe(&self, name: &str, native: impl Future<Output = Result<Native, ProviderError>>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        #[derive(Deserialize)]
        struct Custom {
            domains: Vec<Domain>,
        }
        let (managed, custom) = (self.read::<Domain>([name, "domains", "managed"]), self.read::<Custom>([name, "domains", "custom"]));
        let locks = self.read::<Locks>([name, "lock"]);
        let (native, managed, custom, locks, lifecycle, cors) = futures::join!(native, managed, custom, locks, self.storage.lifecycle(name), self.storage.cors(name));
        let Some(Native { creation_date, location, .. }) = present(native)? else { return Ok(None) };
        let days = locks.as_ref().ok().and_then(Locks::retained_days);
        let served = custom.map(|custom| custom.domains.into_iter().find(|custom| custom.enabled));
        let observed = Bucket {
            access: served.and_then(|served| served.map_or_else(|| managed.map(|managed| Access::Switch(managed.enabled)), |served| Ok(Access::Served(served.name)))),
            versioning: Err(PROVIDER.refuse(name, Refusal::Unsupported("R2 keeps one version of each object"))),
            lifecycle,
            cors,
            object_lock: locks.map(|locks| locks.configuration(self.storage.now())),
            retained: Ok(Retained { default_days: days, days, .. }),
            encryption: Ok([ServerSideEncryption::Aes256.as_str().to_owned()].into()),
            ..
        };
        let location = Location { region: location.map(|location| location.to_ascii_lowercase()), zone: None };
        Ok(Some(Observation { name: Some(name.to_owned()), location, ..Observation::new(name, creation_date, None, true, observed) }))
    }

    async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => self.put([name, "domains", "managed"], &json!({ "enabled": is_public })).await,
            BucketChange::PutObjectLock { retention_days } => {
                let write = async |stated: Locks| self.put([name, "lock"], &stated).await;
                settled(async || self.read([name, "lock"]).await, |held: &Locks| held.merged(name, *retention_days), write).await.map(drop)
            }
            BucketChange::RetainVersions { .. } => Ok(()),
            BucketChange::Expire { .. } | BucketChange::AllowOrigins(_) | BucketChange::PutVersioning(_) => self.storage.change_bucket(name, change).await,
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
    fn list(&self) -> Discovery<'_, Bucket> {
        #[derive(Deserialize)]
        struct Page {
            result: Listing,
            result_info: Next,
        }
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Native>,
        }
        #[derive(Deserialize)]
        struct Next {
            cursor: Option<String>,
        }
        let listed = pages(PROVIDER, None::<String>, async |cursor| {
            let request = self.request(Method::GET, [])?.query(&[("per_page", Some("1000")), ("cursor", cursor.as_deref())]);
            let Page { result, result_info } = self.api.send(request).await?.decode()?;
            Ok((result.buckets, Ok(result_info.cursor.filter(|next| !next.is_empty()).map(Some))))
        });
        let observed = listed.map_ok(|buckets| stream::iter(buckets).map(async |native: Native| self.observe(&native.name.clone(), ready(Ok(native))).await).buffered(CONCURRENT_READS));
        observed.try_flatten().try_filter_map(async |found| Ok(found)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.observe(name, self.read([name])).await,
            Lookup::Owner(owner) => Err(PROVIDER.refuse(format_args!("the bucket of {owner}"), Refusal::Unsupported("R2 records no owner on a bucket. Look it up by its name"))),
        }
    }

    async fn recover(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, _): <Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        self.api.write::<IgnoredAny>(self.request(Method::POST, [])?.json(&json!({ "name": name }))).await.map(|_| Submission::new(name, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let name = &found.identity.id;
        in_turn(&found.observed.required(name, spec, PROVIDER)?, |change| self.change_bucket(name, change)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        present(self.api.write::<IgnoredAny>(self.request(Method::DELETE, [found.identity.id.as_str()])?).await).map(|_| None)
    }
}
