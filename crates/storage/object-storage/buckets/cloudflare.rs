use async_trait::async_trait;
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Progress, Provider, ProviderError, Refusal, Replay, Resource, Scope, Submission, Supplier};

use super::access::Access;
use super::{Bucket, BucketChange, BucketSpec, CONCURRENT_READS, planned};
use crate::client::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const RULE: &str = "retention";

const DAY: u64 = 86_400;

const PAGE: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Buckets {
    pub client: Client,
    pub account: String,
    pub storage: ObjectStorage,
}

#[async_trait]
impl Scope for Buckets {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.storage.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl Supplier<Bucket> for Buckets {
    fn list(&self) -> Discovery<'_, Bucket> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Native>,
        }
        let listed = pages(PROVIDER, None::<String>, async |last| {
            let query = [("per_page", Some(PAGE.to_string())), ("start_after", last)].into_iter().filter_map(|(field, value)| Some((field, value?))).collect::<Vec<_>>();
            let Listing { buckets } = self.client.read(self.request(Method::GET, &[])?.query(&query)).await?;
            let next = buckets.last().filter(|_| buckets.len() == PAGE).map(|native| Some(native.name.clone()));
            Ok((buckets, Ok(next)))
        });
        listed.map_ok(|buckets| stream::iter(buckets).map(|native| self.observe(native)).buffered(CONCURRENT_READS)).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return Ok(None) };
        match self.read::<Native>(&[name]).await? {
            Some(native) => self.observe(native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, (name, _): (&str, BucketSpec), _: Uuid) -> Result<Submission, ProviderError> {
        self.read::<Native>(&[name]).await?.is_none().ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the account already has a bucket with the name")))?;
        let created = self.client.write::<Native>(self.request(Method::POST, &[])?.json(&json!({ "name": name }))).await?;
        Ok(Submission::new(created.name, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Bucket>, change: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        for step in planned(found, *change, PROVIDER)? {
            self.change_bucket(&found.identity.id, &step).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["accounts", &self.account, "r2", "buckets", &found.identity.id]).await.map(|()| None)
    }
}

#[derive(Deserialize)]
struct Native {
    name: String,
    creation_date: String,
    location: Option<String>,
}

#[derive(Deserialize)]
struct ManagedDomain {
    enabled: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Locks {
    #[serde(default)]
    rules: Vec<LockRule>,
}

#[derive(Deserialize, Serialize)]
struct LockRule {
    id: String,
    enabled: bool,
    #[serde(default)]
    prefix: Option<String>,
    condition: Value,
}

impl Locks {
    fn configuration(&self) -> Option<ObjectLockConfiguration> {
        let held = self.rules.iter().find(|rule| rule.id == RULE && rule.enabled && rule.prefix.as_deref().is_none_or(str::is_empty))?;
        let days = held.condition.get("maxAgeSeconds").and_then(Value::as_u64).and_then(|seconds| i32::try_from(seconds / DAY).ok())?;
        let retention = DefaultRetention::builder().mode(ObjectLockRetentionMode::Governance).days(days).build();
        Some(ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).rule(ObjectLockRule::builder().default_retention(retention).build()).build())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => self.write(&[name, "domains", "managed"], &json!({ "enabled": is_public })).await,
            BucketChange::PutObjectLock { retention_days } => {
                let held = self.read::<Locks>(&[name, "lock"]).await?.unwrap_or_default();
                let stated = retention_days.map(|days| LockRule {
                    id: RULE.to_owned(),
                    enabled: true,
                    prefix: Some(String::new()),
                    condition: json!({ "type": "Age", "maxAgeSeconds": u64::from(days) * DAY }),
                });
                self.write(&[name, "lock"], &Locks { rules: held.rules.into_iter().filter(|rule| rule.id != RULE).chain(stated).collect() }).await
            }
            BucketChange::RetainVersions { .. } => Ok(()),
            BucketChange::ChangeLifecycle(_) => self.storage.change_bucket(name, change).await,
            BucketChange::PutPublicAccessBlock(_) | BucketChange::ChangePolicy(_) | BucketChange::PutVersioning(_) => Err(PROVIDER.refuse(name, Refusal::Unsupported("R2 has no such setting"))),
        }
    }

    async fn observe(&self, Native { name, creation_date, location }: Native) -> Result<Observation<Bucket>, ProviderError> {
        let access = async { self.read::<ManagedDomain>(&[&name, "domains", "managed"]).await.map(|managed| Access::Switch(managed.is_some_and(|managed| managed.enabled))) };
        let rules = async { self.read::<Locks>(&[&name, "lock"]).await.map(|locks| locks.and_then(|held| held.configuration())) };
        let (access, object_lock, lifecycle) = futures::join!(access, rules, self.storage.lifecycle(&name));
        let days = object_lock.as_ref().ok().and_then(|lock| super::default_retention(lock.as_ref())?.days()).and_then(|days| u32::try_from(days).ok());
        let versioning = Err(PROVIDER.refuse(&name, Refusal::Unsupported("R2 keeps one version of each object")));
        let observed = Bucket { access, versioning, lifecycle, object_lock, retained_days: Ok(days), .. };
        let location = Location { region: location.map(|location| location.to_ascii_lowercase()), zone: None };
        Ok(Observation { name: Some(name.clone()), location, ..Observation::new(&name, creation_date, None, true, observed) })
    }

    fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder, ProviderError> {
        self.client.request(method, ["accounts", &self.account, "r2", "buckets"].into_iter().chain(path.iter().copied()))
    }

    async fn read<T>(&self, path: &[&str]) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        match self.client.read(self.request(Method::GET, path)?).await {
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            answer => answer.map(Some),
        }
    }

    async fn write(&self, path: &[&str], body: &(impl Serialize + Sync)) -> Result<(), ProviderError> { self.client.write::<IgnoredAny>(self.request(Method::PUT, path)?.json(body)).await.map(drop) }
}
