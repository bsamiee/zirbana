use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_s3::types::{BucketVersioningStatus, CorsRule, ObjectLockRetentionMode};
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::http::{self, Grant, Protocol, Response};
use zirbana_accounts::object_store;
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Identity, Location, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Status, Submission, Supplier, gone,
    present, uncontended,
};

use super::access::PublicAccess;
use super::changes::Setting;
use super::retention::{ObjectLock, Retention};
use super::rules::{Expiration, Lifecycle, ManagedRule, browser_rule};
use super::{Bucket, Versions, has_owned_bucket, marked, planned};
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
        let (grant, Authorization { account_id: account, api_info: ApiInfo { storage_api: StorageApi { native, s3, allowed } }, .. }) = issuer.clone().authorize().await?;
        let region = s3.host_str().and_then(|host| host.strip_prefix("s3.")?.split_once('.')).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?.0;
        let storage = ObjectStorage::open(PROVIDER, &key.config(s3.as_str(), region).build());
        let objects = object_store::Bucket::s3(PROVIDER, s3.as_str(), region, key, "");
        let api = http::Client::hosted(PROVIDER, native.as_str())?.at(["b2api", "v4"])?.issued(move || issuer.clone().authorize().map_ok(|(grant, _)| grant), Some(grant));
        let api = api.with_protocol(Protocol { open, sends_nulls: true, .. });
        let granted = allowed.buckets.map_or_else(|| vec![None], |buckets| buckets.into_iter().map(|bucket| Some(bucket.id)).collect());
        Ok(Self { storage, objects, api, account, granted })
    }

    pub fn bucket(&self, name: &str) -> object_store::Bucket { object_store::Bucket { name: name.to_owned(), ..self.objects.clone() } }
}

#[derive(Clone)]
struct Authorizer {
    api: http::Client,
    id: String,
    secret: SecretString,
}

impl Authorizer {
    async fn authorize(self) -> Result<(Grant, Authorization), ProviderError> {
        let request = self.api.request(Method::GET, ["b2_authorize_account"])?.basic_auth(&self.id, Some(self.secret.expose_secret()));
        let authorization = self.api.send(request).await?.decode::<Authorization>()?;
        Ok((Grant::new(PROVIDER, "", authorization.token.expose_secret(), None)?, authorization))
    }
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
    fn object_lock(&self) -> ObjectLock {
        let DefaultFileRetention { mode, period } = &self.default_retention;
        let days = period.map(|period| match period {
            Period::Days(days) => ObjectLock::in_days(Some(days), None),
            Period::Years(years) => ObjectLock::in_days(None, Some(years)),
        });
        let mode = mode.as_deref().map(|mode| ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase()));
        ObjectLock { enabled: self.is_file_lock_enabled, mode, days: days.flatten(), event_hold_days: None }
    }
}

impl From<ObjectLock> for FileLock {
    fn from(ObjectLock { enabled, mode, days, .. }: ObjectLock) -> Self {
        Self { is_file_lock_enabled: enabled, default_retention: DefaultFileRetention { mode: mode.map(|mode| mode.as_str().to_ascii_lowercase()), period: days.map(Period::Days) } }
    }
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
    unfinished_days: Option<NonZero<i32>>,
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
    fn marked(self, marks: &[(String, Option<String>)]) -> Self { Self { bucket_info: marked(self.bucket_info, marks), ..self } }

    fn owns(&self, rule: &LifecycleRuleRecord) -> bool {
        let recorded = self.bucket_info.get(ManagedRule::Expiration.id()).and_then(|text| http::parse::<LifecycleRuleRecord>(text.as_bytes()).ok());
        recorded == Some(LifecycleRuleRecord { others: Map::new(), ..rule.clone() })
    }

    fn retention(&self) -> Result<Retention, ProviderError> { Retention::read(PROVIDER, self.file_lock_configuration.read(&self.bucket_name)?.object_lock(), &self.bucket_info) }

    fn lifecycle(&self) -> Result<Lifecycle, ProviderError> {
        let rules = self.lifecycle_rules.iter().map(|record @ LifecycleRuleRecord { prefix, days, replaced_days, unfinished_days, .. }| {
            let expiration = Expiration { days: *days, replaced_days: *replaced_days, unfinished_days: *unfinished_days };
            expiration.rule(self.owns(record).then(|| ManagedRule::Expiration.id()), prefix)
        });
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
            Setting::Retention(days) => match self.retention()?.merged(*days) {
                Some(Retention { lock, recorded }) => Ok(Self { file_lock_configuration: Protected { value: Some(lock.into()) }, ..self }.marked(&recorded.marks())),
                None => Ok(self),
            },
            Setting::Expiration(expiration) => {
                let desired =
                    expiration.stated().map(|Expiration { days, replaced_days, unfinished_days }| LifecycleRuleRecord { days, replaced_days, unfinished_days, ..LifecycleRuleRecord::default() });
                let mark = desired.as_ref().map(|rule| json!(rule).to_string());
                let lifecycle_rules = self.lifecycle_rules.iter().filter(|rule| !self.owns(rule)).cloned().chain(desired).collect();
                Ok(Self { lifecycle_rules, ..self }.marked(&[(ManagedRule::Expiration.id().to_owned(), mark)]))
            }
            Setting::Origins(origins) => {
                let desired = browser_rule(origins).map_err(|refusal| PROVIDER.refuse(&self.bucket_name, refusal))?.map(CorsRuleRecord::from);
                let cors_rules = self.cors_rules.into_iter().filter(|rule| !ManagedRule::BrowserAccess.names(Some(&rule.cors_rule_name))).chain(desired).collect();
                Ok(Self { cors_rules, ..self })
            }
            Setting::Versioning(_) | Setting::PublicAccessBlock(_) => Ok(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    fn observe(&self, native: BucketRecord) -> Observation<Bucket> {
        let name = &native.bucket_name;
        let observed = Bucket {
            access: Ok(PublicAccess::Switch(native.bucket_type == BucketType::AllPublic)),
            public_access_block: Err(PROVIDER.refuse(name, Refusal::Unsupported("B2 has no access block"))),
            versioning: Ok(Some(BucketVersioningStatus::Enabled)),
            lifecycle: native.lifecycle(),
            cors: native.cors_rules.iter().map(CorsRuleRecord::read).collect(),
            retention: native.retention(),
            encryption: native.default_server_side_encryption.read(name).map(|encryption| encryption.algorithm.iter().cloned().collect()),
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
        uncontended(self.limits(), Status::Conflict, attempt).await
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
    answer.accepted_or(|answer| match http::parse(&answer.body) {
        Ok(Fault::BadBucketId) => Status::Absent.into(),
        Ok(Fault::DuplicateBucketName) => Status::Conflict.into(),
        Err(_) => answer.answer(),
    })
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

    async fn find_by_id(&self, name: &str) -> Result<Option<Observation<Bucket>>, ProviderError> {
        self.list_buckets(Some(name), None).await.map(|mut buckets| buckets.pop().map(|native| self.observe(native)))
    }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let info = json!({ (Owner::KEY): owner });
        let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": info, "fileLockEnabled": spec.versions == Versions::Locked });
        match self.api.submit(Method::POST, ["b2_create_bucket"], Some(&body)).await {
            Err(error) if error.status() == Status::Conflict && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, ())),
            answer => answer.map(|operation| Submission::new(name, operation)),
        }
    }

    async fn mark(&self, bucket: &Observation<Bucket>, owner: Uuid) -> Result<Operation, ProviderError> {
        let with_owner = |native: BucketRecord| match Owner::among(&native.bucket_info) {
            current if current == bucket.owner || current == Some(Owner::Request(owner)) => Ok(native.marked(&[(Owner::KEY.to_owned(), Some(owner.to_string()))])),
            _ => Err(PROVIDER.refuse(&bucket.identity.id, Refusal::Foreign)),
        };
        self.revise(&bucket.identity.immutable, with_owner).await.map(|_| Operation::default())
    }

    async fn apply(&self, bucket: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let changes = planned(self, bucket, spec)?;
        let Identity { id: name, immutable: id } = &bucket.identity;
        let native = self.revise(id, |current| changes.iter().try_fold(current, |current, change| current.merged(&change.setting))).await?;
        let retention_days = changes.iter().find_map(|change| if let Setting::Retention(days) = change.setting { Some(days) } else { None });
        let Some(days) = retention_days else { return Ok(Operation::default()) };
        let holding = async {
            let (recorded, held) = self.storage.hold_versions(name, days, native.retention()?.recorded).await?;
            self.revise(id, |current| Ok(current.marked(&recorded.marks()))).await?;
            held
        };
        let is_changed = bucket.revision != Some(native.revision.to_string());
        Box::pin(holding).await.map(Operation::from).map_err(|error| if is_changed { error.unconfirmed() } else { error })
    }

    async fn delete(&self, bucket: &Observation<Bucket>, _: Uuid) -> Result<Operation, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": bucket.identity.immutable });
        gone(self.api.submit(Method::POST, ["b2_delete_bucket"], Some(&body)).await)
    }
}
