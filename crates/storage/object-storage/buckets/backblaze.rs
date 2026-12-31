use core::{iter, num::NonZero};
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use aws_sdk_s3::types::{BucketVersioningStatus, CorsRule, DefaultRetention, ObjectLockRetentionMode};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::http::{self, Grant, Issuer, Protocol, Response};
use zirbana_accounts::object_store;
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Location, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, gone, present,
    uncontended,
};

use super::access::Access;
use super::changes::Setting;
use super::retention::{ObjectLock, RetentionState};
use super::rules::{Lifecycle, ManagedRule, browser_rule, lifecycle_rule};
use super::{Bucket, Reading, Versions, has_owned_bucket, marked, planned};
use crate::capabilities::Capabilities;
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Backblaze;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNT]

#[derive(Debug)]
pub struct Buckets {
    pub storage: ObjectStorage,
    objects: object_store::Bucket,
    api: http::Client,
    account: String,
    granted: Vec<Option<String>>,
}

impl Buckets {
    pub async fn open(key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let issuer = Authorizer { api: http::Client::hosted(PROVIDER, "https://api.backblazeb2.com/b2api/v4/")?, id: key.id.to_owned(), secret: key.secret.into() };
        let Authorization { account_id: account, token, api_info: ApiInfo { storage_api: StorageApi { native, s3, allowed } } } = issuer.authorize().await?;
        let region = s3.host_str().and_then(|host| host.strip_prefix("s3.")?.split_once('.')).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?.0;
        let storage = ObjectStorage::open(PROVIDER, &key.config(s3.as_str(), region).build());
        let objects = object_store::Bucket::s3(PROVIDER, s3.as_str(), region, key, "");
        let api = http::Client::hosted(PROVIDER, native.as_str())?.at(["b2api", "v4"])?.authorized("", token.expose_secret())?;
        let api = api.issued(Arc::new(issuer)).with_protocol(Protocol { open, .. });
        let granted = allowed.buckets.map_or_else(|| vec![None], |buckets| buckets.into_iter().map(|bucket| Some(bucket.id)).collect());
        Ok(Self { storage, objects, api, account, granted })
    }

    pub fn bucket(&self, name: &str) -> object_store::Bucket { object_store::Bucket { name: name.to_owned(), ..self.objects.clone() } }
}

#[derive(Debug)]
struct Authorizer {
    api: http::Client,
    id: String,
    secret: SecretString,
}

impl Authorizer {
    async fn authorize(&self) -> Result<Authorization, ProviderError> {
        self.api.send(self.api.request(Method::GET, ["b2_authorize_account"])?.basic_auth(&self.id, Some(self.secret.expose_secret()))).await?.decode()
    }
}

#[async_trait]
impl Issuer for Authorizer {
    async fn issue(&self) -> Result<Grant, ProviderError> { Grant::new(PROVIDER, "", self.authorize().await?.token.expose_secret(), None) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Authorization {
    account_id: String,
    #[serde(rename = "authorizationToken")]
    token: SecretString,
    api_info: ApiInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiInfo {
    storage_api: StorageApi,
}

#[derive(Deserialize)]
struct StorageApi {
    #[serde(rename = "apiUrl")]
    native: Url,
    #[serde(rename = "s3ApiUrl")]
    s3: Url,
    allowed: Allowed,
}

#[derive(Deserialize)]
struct Allowed {
    buckets: Option<Vec<Granted>>,
}

#[derive(Deserialize)]
struct Granted {
    id: String,
}

// --- [BUCKET]

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum BucketType {
    AllPrivate,
    AllPublic,
    #[serde(untagged)]
    Other(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BucketRecord {
    bucket_id: String,
    bucket_name: String,
    bucket_type: BucketType,
    #[serde(default)]
    bucket_info: BTreeMap<String, String>,
    #[serde(default)]
    lifecycle_rules: Vec<LifecycleRuleRecord>,
    #[serde(default)]
    cors_rules: Vec<CorsRuleRecord>,
    file_lock_configuration: Protected<FileLock>,
    default_server_side_encryption: Protected<Encryption>,
    revision: u64,
}

#[derive(Deserialize)]
struct Protected<T> {
    value: Option<T>,
}

impl<T> Protected<T> {
    fn read(&self, bucket: &str) -> Result<&T, ProviderError> { self.value.as_ref().ok_or_else(|| PROVIDER.refuse(bucket, Refusal::State("the application key may not read the setting"))) }
}

#[derive(Deserialize)]
struct Encryption {
    algorithm: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileLock {
    is_file_lock_enabled: bool,
    default_retention: DefaultFileRetention,
}

#[derive(Default, Deserialize, Serialize)]
struct DefaultFileRetention {
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    period: Option<Period>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "unit", content = "duration", rename_all = "lowercase")]
enum Period {
    Days(i32),
    Years(i32),
}

impl FileLock {
    fn object_lock(&self) -> Option<ObjectLock> {
        let default_retention = self.default_retention.mode.as_deref().zip(self.default_retention.period).map(|(mode, period)| {
            let retention = DefaultRetention::builder().mode(ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase()));
            let retention = match period {
                Period::Days(days) => retention.days(days),
                Period::Years(years) => retention.years(years),
            };
            retention.build()
        });
        self.is_file_lock_enabled.then_some(ObjectLock { default_retention })
    }
}

impl From<DefaultRetention> for DefaultFileRetention {
    fn from(value: DefaultRetention) -> Self { Self { mode: value.mode.map(|mode| mode.as_str().to_ascii_lowercase()), period: value.days.map(Period::Days).or(value.years.map(Period::Years)) } }
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
struct LifecycleRuleRecord {
    #[serde(rename = "fileNamePrefix")]
    prefix: String,
    #[serde(rename = "daysFromUploadingToHiding")]
    days: Option<NonZero<i32>>,
    #[serde(rename = "daysFromHidingToDeleting")]
    replaced_days: Option<NonZero<i32>>,
    #[serde(rename = "daysFromStartingToCancelingUnfinishedLargeFiles")]
    abandoned_days: Option<NonZero<i32>>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CorsRuleRecord {
    cors_rule_name: String,
    allowed_origins: Vec<String>,
    allowed_operations: Vec<String>,
    allowed_headers: Option<Vec<String>>,
    expose_headers: Option<Vec<String>>,
    max_age_seconds: Option<i32>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl CorsRuleRecord {
    fn read(&self) -> Result<CorsRule, ProviderError> {
        let methods = self.allowed_operations.iter().map(|operation| operation.strip_prefix("s3_").map_or_else(|| operation.clone(), str::to_ascii_uppercase));
        let rule = CorsRule::builder().id(&self.cors_rule_name).set_allowed_methods(Some(methods.collect())).set_allowed_origins(Some(self.allowed_origins.clone()));
        let rule = rule.set_allowed_headers(self.allowed_headers.clone()).set_expose_headers(self.expose_headers.clone()).set_max_age_seconds(self.max_age_seconds);
        rule.build().map_err(ProviderError::sdk(PROVIDER, "read the bucket's cross-origin rules"))
    }
}

impl From<CorsRule> for CorsRuleRecord {
    fn from(value: CorsRule) -> Self {
        let CorsRule { id, allowed_origins, allowed_methods, allowed_headers, expose_headers, max_age_seconds, .. } = value;
        let allowed_operations = allowed_methods.iter().map(|method| format!("s3_{}", method.to_ascii_lowercase())).collect();
        Self { cors_rule_name: id.unwrap_or_default(), allowed_origins, allowed_operations, allowed_headers, expose_headers, max_age_seconds, others: Map::new() }
    }
}

impl BucketRecord {
    fn marked(self, marks: impl IntoIterator<Item = (String, Option<String>)>) -> Self { Self { bucket_info: marked(self.bucket_info, marks), ..self } }

    fn owns(&self, rule: &LifecycleRuleRecord) -> bool {
        let recorded = self.bucket_info.get(ManagedRule::Expiration.id()).and_then(|text| http::parse::<LifecycleRuleRecord>(text.as_bytes()).ok());
        recorded == Some(LifecycleRuleRecord { others: Map::new(), ..rule.clone() })
    }

    fn retention(&self) -> Result<RetentionState, ProviderError> { RetentionState::read(PROVIDER, &self.bucket_info) }

    fn lifecycle(&self) -> Result<Lifecycle, ProviderError> {
        let id = |record: &LifecycleRuleRecord| self.owns(record).then(|| ManagedRule::Expiration.id());
        let rules = self.lifecycle_rules.iter().map(|record| lifecycle_rule(id(record), &record.prefix, [record.days, record.replaced_days, record.abandoned_days]));
        let rules = rules.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read the bucket's lifecycle rules"))?;
        Ok(Lifecycle { rules, smallest_transition: None })
    }

    fn settings(&self) -> [(&'static str, Value); 6] {
        let lock = self.file_lock_configuration.value.as_ref();
        [
            ("bucketType", json!(self.bucket_type)),
            ("bucketInfo", json!(self.bucket_info)),
            ("lifecycleRules", json!(self.lifecycle_rules)),
            ("corsRules", json!(self.cors_rules)),
            ("fileLockEnabled", json!(lock.map(|lock| lock.is_file_lock_enabled))),
            ("defaultRetention", json!(lock.map(|lock| &lock.default_retention))),
        ]
    }

    fn merged(self, setting: &Setting) -> Result<Self, ProviderError> {
        match setting {
            Setting::Public(is_public) => Ok(Self { bucket_type: if *is_public { BucketType::AllPublic } else { BucketType::AllPrivate }, ..self }),
            Setting::Retention(days) => {
                let lock = self.file_lock_configuration.read(&self.bucket_name)?.object_lock();
                let Some((retention, recorded)) = self.retention()?.next(lock.as_ref(), *days) else { return Ok(self) };
                let default_retention = retention.map_or_default(DefaultFileRetention::from);
                let value = Some(FileLock { is_file_lock_enabled: lock.is_some() || days.is_some(), default_retention });
                Ok(Self { file_lock_configuration: Protected { value }, ..self }.marked(recorded.marks()))
            }
            Setting::Expiration(expiration) => {
                let desired = expiration.native().map(|[days, replaced_days, abandoned_days]| LifecycleRuleRecord { days, replaced_days, abandoned_days, ..LifecycleRuleRecord::default() });
                let mark = desired.as_ref().map(|rule| json!(rule).to_string());
                let lifecycle_rules = self.lifecycle_rules.iter().filter(|rule| !self.owns(rule)).cloned().chain(desired).collect();
                Ok(Self { lifecycle_rules, ..self }.marked([(ManagedRule::Expiration.id().to_owned(), mark)]))
            }
            Setting::Origins(origins) => {
                let desired = browser_rule(origins).map_err(|refusal| PROVIDER.refuse(&self.bucket_name, refusal))?.map(CorsRuleRecord::from);
                let cors_rules = self.cors_rules.into_iter().filter(|rule| !ManagedRule::BrowserAccess.names(Some(&rule.cors_rule_name))).chain(desired).collect();
                Ok(Self { cors_rules, ..self })
            }
            Setting::RetainedVersions(_) | Setting::Versioning(_) | Setting::IgnoredAcls => Ok(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    fn observe(&self, native: BucketRecord) -> Observation<Bucket> {
        let name = &native.bucket_name;
        let observed = Bucket {
            access: Reading::Known(Access::Switch(native.bucket_type == BucketType::AllPublic)),
            versioning: Reading::Known(Some(BucketVersioningStatus::Enabled)),
            lifecycle: native.lifecycle().into(),
            cors: native.cors_rules.iter().map(CorsRuleRecord::read).collect::<Result<_, _>>().into(),
            object_lock: native.file_lock_configuration.read(name).map(FileLock::object_lock).into(),
            retention: native.retention().into(),
            encryption: native.default_server_side_encryption.read(name).map(|encryption| encryption.algorithm.iter().cloned().collect()).into(),
            ..
        };
        let observation = Observation::new(name, &native.bucket_id, Owner::among(&native.bucket_info), Condition::Ready, observed);
        Observation { location: self.storage.location().clone(), revision: Some(native.revision.to_string()), name: Some(native.bucket_name), ..observation }
    }

    async fn revise(&self, id: &str, merged: impl Fn(BucketRecord) -> Result<BucketRecord, ProviderError> + Sync) -> Result<BucketRecord, ProviderError> {
        let attempt = async || {
            let current = self.list_buckets(None, Some(id)).await?.pop().ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            let (revision, settings) = (current.revision, current.settings());
            let desired = merged(current)?;
            let fields = iter::zip(desired.settings(), settings).filter(|(field, before)| field != before).map(|(field, _)| field).collect::<Vec<_>>();
            if fields.is_empty() {
                return Ok(desired);
            }
            let guard = [("accountId", json!(self.account)), ("bucketId", json!(id)), ("ifRevisionIs", json!(revision))];
            self.api.write(Method::POST, ["b2_update_bucket"], &iter::chain(guard, fields).collect::<Value>()).await
        };
        uncontended(self.limits(), |error| error.status() == Some(StatusCode::CONFLICT), attempt).await
    }

    async fn extend_retention(&self, name: &str, native: BucketRecord, days: u16) -> Result<(), ProviderError> {
        let escaped = self.storage.backfill_retention(name, days, native.retention()?).await?;
        let recorded = |current: BucketRecord| {
            let marks = current.retention()?.backfilled(days, escaped.as_ref().map(|(begun, _)| *begun)).marks();
            Ok(current.marked(marks))
        };
        self.revise(&native.bucket_id, recorded).await?;
        escaped.map_or(Ok(()), |(_, refused)| Err(refused))
    }

    async fn list_buckets(&self, name: Option<&str>, id: Option<&str>) -> Result<Vec<BucketRecord>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<BucketRecord>,
        }
        let body = http::omit_nulls(json!({ "accountId": self.account, "bucketTypes": ["all"], "bucketName": name, "bucketId": id }));
        Ok(present(self.api.ask::<Listing>(["b2_list_buckets"], &body).await)?.map_or_default(|listing| listing.buckets))
    }
}

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    #[serde(tag = "code", rename_all = "snake_case")]
    enum Fault {
        BadBucketId,
        DuplicateBucketName,
    }
    let status = match http::parse(&answer.body) {
        Ok(Fault::BadBucketId) => StatusCode::NOT_FOUND,
        Ok(Fault::DuplicateBucketName) => StatusCode::CONFLICT,
        Err(_) => answer.status,
    };
    Response { status, ..answer }.accepted()
}

#[async_trait]
impl Scope for Buckets {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.storage.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Bucket> for Buckets {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { Capabilities::of(PROVIDER) }

    fn list(&self) -> Discovery<'_, Bucket> {
        let listed = stream::iter(self.granted.clone()).map(async |id| self.list_buckets(None, id.as_deref()).await).buffered(self.limits().concurrency.get());
        listed.map_ok(|buckets| stream::iter(buckets.into_iter().map(|native| Ok(self.observe(native))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.list_buckets(Some(name), None).await.map(|mut buckets| buckets.pop().map(|native| self.observe(native))),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    fn check(&self, (name, spec): &<Bucket as Resource>::Request<'_>) -> Result<(), ProviderError> { self.storage.require(name, spec.admitted(self.capabilities())) }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let info = json!({ (Owner::KEY): owner });
        let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": info, "fileLockEnabled": spec.versions == Versions::Locked });
        match self.api.submit(Method::POST, ["b2_create_bucket"], Some(&body)).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, ())),
            answer => answer.map(|operation| Submission::new(name, operation)),
        }
    }

    async fn mark(&self, bucket: &Observation<Bucket>, owner: Uuid) -> Result<Operation, ProviderError> {
        let with_owner = |native: BucketRecord| match Owner::among(&native.bucket_info) {
            current if current == bucket.owner || current == Some(Owner::Request(owner)) => Ok(native.marked([(Owner::KEY.to_owned(), Some(owner.to_string()))])),
            _ => Err(PROVIDER.refuse(&bucket.identity.id, Refusal::Foreign)),
        };
        self.revise(&bucket.identity.immutable, with_owner).await.map(|_| Operation::default())
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let changes = planned(self, bucket, spec)?;
        let native = self.revise(&bucket.identity.immutable, |current| changes.iter().try_fold(current, |current, change| current.merged(&change.setting))).await?;
        let retained_days = changes.iter().find_map(|change| if let Setting::RetainedVersions(days) = change.setting { Some(days) } else { None });
        let extended = OptionFuture::from(retained_days.map(|days| Box::pin(self.extend_retention(&bucket.identity.id, native, days)))).await.transpose();
        extended.map(|_| Operation::default()).map_err(|error| if changes.len() > 1 { error.unconfirmed() } else { error })
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Operation, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": bucket.identity.immutable });
        gone(self.api.submit(Method::POST, ["b2_delete_bucket"], Some(&body)).await)
    }
}
