use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketVersioningStatus, CorsRule, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    ObjectLockConfiguration, ObjectLockRetentionMode,
};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::http::{self, Grant, Issuer};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier};

use super::access::Access;
use super::lifecycle::{ABANDONED_UPLOAD_DAYS, RULE};
use super::retention::{default_retention, enabled};
use super::{Bucket, BucketChange, CONCURRENT_READS, Retained, cors, in_turn, is_made};
use crate::client::{AddressingStyle, ObjectStorage};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Backblaze;

const EXPIRATION: &str = "expiration-rule";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNT]

#[derive(Debug)]
pub struct Buckets {
    pub storage: ObjectStorage,
    api: http::Client,
    account: String,
    granted: Vec<Option<String>>,
}

impl Buckets {
    pub async fn open(key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let issuer = Key { api: http::Client::hosted(PROVIDER, "https://api.backblazeb2.com/b2api/v4/")?, id: key.id.to_owned(), secret: key.secret.into() };
        let Authorization { account_id: account, token, api_info: ApiInfo { storage_api: StorageApi { native, s3, allowed } } } = issuer.authorize().await?;
        let region = s3.host_str().and_then(|host| host.strip_prefix("s3.")?.split_once('.')).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?.0;
        let storage = ObjectStorage::of(PROVIDER, s3.as_str(), region, key, AddressingStyle::Path);
        let api = http::Client::new(PROVIDER, http::client()?, native.join("b2api/v4/").map_err(ProviderError::sdk(PROVIDER, "address the API"))?)?
            .authorized("", token.expose_secret())?
            .issued(Arc::new(issuer));
        let granted = allowed.buckets.map_or_else(|| vec![None], |buckets| buckets.into_iter().map(|bucket| Some(bucket.id)).collect());
        Ok(Self { storage, api, account, granted })
    }
}

#[derive(Debug)]
struct Key {
    api: http::Client,
    id: String,
    secret: SecretString,
}

impl Key {
    async fn authorize(&self) -> Result<Authorization, ProviderError> {
        self.api.send(self.api.request(Method::GET, ["b2_authorize_account"])?.basic_auth(&self.id, Some(self.secret.expose_secret()))).await?.decode()
    }
}

#[async_trait]
impl Issuer for Key {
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

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Code {
    BadBucketId,
    DuplicateBucketName,
}

impl Code {
    fn of(error: &ProviderError) -> Option<Self> {
        #[derive(Deserialize)]
        struct Fault {
            code: Code,
        }
        match error {
            ProviderError::Answered { body, .. } => http::parse::<Fault>(body.as_bytes()).ok().map(|fault| fault.code),
            _ => None,
        }
    }
}

// --- [BUCKET]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Native {
    bucket_id: String,
    bucket_name: String,
    bucket_type: String,
    #[serde(default)]
    bucket_info: BTreeMap<String, String>,
    #[serde(default)]
    lifecycle_rules: Vec<NativeRule>,
    #[serde(default)]
    cors_rules: Vec<NativeCors>,
    file_lock_configuration: Protected<FileLock>,
    default_server_side_encryption: Protected<Value>,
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
#[serde(rename_all = "camelCase")]
struct FileLock {
    is_file_lock_enabled: bool,
    default_retention: NativeRetention,
}

#[derive(Clone, Deserialize, Serialize)]
struct NativeRetention {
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
    fn configuration(&self) -> Option<ObjectLockConfiguration> {
        let retention = self.default_retention.mode.as_deref().zip(self.default_retention.period).map(|(mode, period)| {
            let retention = DefaultRetention::builder().mode(ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase()));
            match period {
                Period::Days(days) => retention.days(days),
                Period::Years(years) => retention.years(years),
            }
            .build()
        });
        self.is_file_lock_enabled.then(|| enabled(retention))
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeRule {
    file_name_prefix: String,
    days_from_uploading_to_hiding: Option<NonZero<u32>>,
    days_from_hiding_to_deleting: Option<NonZero<u32>>,
    days_from_starting_to_canceling_unfinished_large_files: Option<i32>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl NativeRule {
    fn read(&self, is_owned: bool) -> Result<LifecycleRule, ProviderError> {
        let expiration = self.days_from_uploading_to_hiding.map(|days| LifecycleExpiration::builder().days(days.get().cast_signed()).build());
        let replaced = self.days_from_hiding_to_deleting.map(|days| NoncurrentVersionExpiration::builder().noncurrent_days(days.get().cast_signed()).build());
        let abandoned = self.days_from_starting_to_canceling_unfinished_large_files.map(|days| AbortIncompleteMultipartUpload::builder().days_after_initiation(days).build());
        let rule = LifecycleRule::builder().set_id(is_owned.then(|| RULE.to_owned())).status(ExpirationStatus::Enabled);
        let rule = rule.filter(LifecycleRuleFilter::builder().prefix(&self.file_name_prefix).build()).set_expiration(expiration).set_noncurrent_version_expiration(replaced);
        rule.set_abort_incomplete_multipart_upload(abandoned).build().map_err(ProviderError::sdk(PROVIDER, "read the bucket's lifecycle rules"))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeCors {
    cors_rule_name: String,
    allowed_origins: Vec<String>,
    allowed_operations: Vec<String>,
    allowed_headers: Option<Vec<String>>,
    expose_headers: Option<Vec<String>>,
    max_age_seconds: Option<i32>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl NativeCors {
    fn read(&self) -> Result<CorsRule, ProviderError> {
        let methods = self.allowed_operations.iter().map(|operation| operation.strip_prefix("s3_").map_or_else(|| operation.clone(), str::to_ascii_uppercase));
        let rule = CorsRule::builder().id(&self.cors_rule_name).set_allowed_methods(Some(methods.collect())).set_allowed_origins(Some(self.allowed_origins.clone()));
        let rule = rule.set_allowed_headers(self.allowed_headers.clone()).set_expose_headers(self.expose_headers.clone()).set_max_age_seconds(self.max_age_seconds);
        rule.build().map_err(ProviderError::sdk(PROVIDER, "read the bucket's cross-origin rules"))
    }
}

impl From<CorsRule> for NativeCors {
    fn from(rule: CorsRule) -> Self {
        Self {
            cors_rule_name: rule.id.unwrap_or_default(),
            allowed_origins: rule.allowed_origins,
            allowed_operations: rule.allowed_methods.iter().map(|method| format!("s3_{}", method.to_ascii_lowercase())).collect(),
            allowed_headers: rule.allowed_headers,
            expose_headers: rule.expose_headers,
            max_age_seconds: rule.max_age_seconds,
            others: Map::new(),
        }
    }
}

impl Native {
    fn marks(&self) -> impl Iterator<Item = (&str, &str)> { self.bucket_info.iter().map(|(key, value)| (key.as_str(), value.as_str())) }

    fn marked(self, stated: impl IntoIterator<Item = (&'static str, Option<String>)>) -> Self {
        let held = self.bucket_info.into_iter().map(|(key, value)| (key, Some(value)));
        let marks = held.chain(stated.into_iter().map(|(key, value)| (key.to_owned(), value))).collect::<BTreeMap<_, _>>();
        Self { bucket_info: marks.into_iter().filter_map(|(key, value)| Some((key, value?))).collect(), ..self }
    }

    fn owns(&self, rule: &NativeRule) -> bool {
        let recorded = self.bucket_info.get(EXPIRATION).and_then(|text| http::parse::<NativeRule>(text.as_bytes()).ok());
        recorded == Some(NativeRule { others: Map::new(), ..rule.clone() })
    }

    fn lifecycle(&self) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
        let rules = self.lifecycle_rules.iter().map(|rule| rule.read(self.owns(rule))).collect::<Result<Vec<_>, _>>()?;
        Ok((!rules.is_empty()).then(|| GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(rules)).build()))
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

    fn merged(self, change: &BucketChange) -> Result<Self, ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => Ok(Self { bucket_type: if *is_public { "allPublic" } else { "allPrivate" }.to_owned(), ..self }),
            BucketChange::PutObjectLock { retention_days } => {
                let held = self.file_lock_configuration.read(&self.bucket_name)?;
                let lock = held.configuration();
                let Some((default, retained)) = Retained::read(PROVIDER, self.marks())?.restated(lock.as_ref(), *retention_days) else { return Ok(self) };
                let default_retention = match default {
                    kept if kept.as_ref() == default_retention(lock.as_ref()) => held.default_retention.clone(),
                    stated => {
                        let mode = stated.as_ref().map(|_| held.default_retention.mode.clone().unwrap_or_else(|| "governance".to_owned()));
                        NativeRetention { mode, period: stated.and_then(|stated| stated.days()).map(Period::Days) }
                    }
                };
                let value = Some(FileLock { is_file_lock_enabled: held.is_file_lock_enabled || retention_days.is_some(), default_retention });
                Ok(Self { file_lock_configuration: Protected { value }, ..self }.marked(retained.marks()))
            }
            BucketChange::Expire { days, replaced_days } => {
                let stated = days.or(*replaced_days).map(|_| NativeRule {
                    file_name_prefix: String::new(),
                    days_from_uploading_to_hiding: *days,
                    days_from_hiding_to_deleting: *replaced_days,
                    days_from_starting_to_canceling_unfinished_large_files: Some(ABANDONED_UPLOAD_DAYS),
                    others: Map::new(),
                });
                let mark = stated.as_ref().map(|rule| json!(rule).to_string());
                let lifecycle_rules = self.lifecycle_rules.iter().filter(|rule| !self.owns(rule)).cloned().chain(stated).collect();
                Ok(Self { lifecycle_rules, ..self }.marked([(EXPIRATION, mark)]))
            }
            BucketChange::AllowOrigins(origins) => {
                let stated = cors::stated(origins, PROVIDER)?.map(NativeCors::from);
                let cors_rules = self.cors_rules.into_iter().filter(|rule| rule.cors_rule_name != cors::RULE).chain(stated).collect();
                Ok(Self { cors_rules, ..self })
            }
            BucketChange::RetainVersions { .. } | BucketChange::PutVersioning(_) => Ok(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    fn observe(&self, native: Native) -> Observation<Bucket> {
        let name = &native.bucket_name;
        let observed = Bucket {
            access: Ok(Access::Switch(native.bucket_type == "allPublic")),
            versioning: Ok(Some(BucketVersioningStatus::Enabled)),
            lifecycle: native.lifecycle(),
            cors: native.cors_rules.iter().map(NativeCors::read).collect(),
            object_lock: native.file_lock_configuration.read(name).map(FileLock::configuration),
            retained: Retained::read(PROVIDER, native.marks()),
            encryption: native.default_server_side_encryption.read(name).map(|held| held.get("algorithm").and_then(Value::as_str).map(str::to_owned).into_iter().collect()),
            ..
        };
        let found = Observation::new(name, &native.bucket_id, Owner::among(native.marks()), true, observed);
        Observation { location: self.storage.location().clone(), revision: Some(native.revision.to_string()), name: Some(native.bucket_name), ..found }
    }

    async fn update(&self, id: &str, wanted: impl Fn(Native) -> Result<Native, ProviderError>) -> Result<Native, ProviderError> {
        let mut refused = BTreeSet::new();
        loop {
            let held = self.natives(None, Some(id)).await?.pop().ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            let (revision, standing) = (held.revision, held.settings());
            let stated = wanted(held)?;
            let fields = iter::zip(stated.settings(), standing).filter(|(field, before)| field != before).map(|(field, _)| field).collect::<Vec<_>>();
            if fields.is_empty() {
                return Ok(stated);
            }
            let guard = [("accountId", json!(self.account)), ("bucketId", json!(id)), ("ifRevisionIs", json!(revision))];
            match self.api.write(Method::POST, ["b2_update_bucket"], &iter::chain(guard, fields).collect::<Value>()).await {
                Err(error) if error.status() == Some(StatusCode::CONFLICT) && refused.insert(revision) => {}
                answer => return answer,
            }
        }
    }

    async fn natives(&self, name: Option<&str>, id: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Native>,
        }
        let body = http::stated(json!({ "accountId": self.account, "bucketTypes": ["all"], "bucketName": name, "bucketId": id }));
        match self.api.ask::<Listing>(["b2_list_buckets"], &body).await {
            Err(error) if Code::of(&error) == Some(Code::BadBucketId) => Ok(Vec::new()),
            listing => listing.map(|listing| listing.buckets),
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
        let listed = stream::iter(self.granted.clone()).map(async |id| self.natives(None, id.as_deref()).await).buffered(CONCURRENT_READS);
        listed.map_ok(|natives| stream::iter(natives.into_iter().map(|native| Ok(self.observe(native))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.natives(Some(name), None).await.map(|mut found| found.pop().map(|native| self.observe(native))),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn recover(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let info = json!({ (Owner::KEY): owner });
        let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": info, "fileLockEnabled": spec.append_only });
        match self.api.write::<IgnoredAny>(Method::POST, ["b2_create_bucket"], &body).await {
            Err(error) if Code::of(&error) == Some(Code::DuplicateBucketName) && is_made(self, name, owner).await? => Ok(Submission::new(name, None)),
            answer => answer.map(|_| Submission::new(name, None)),
        }
    }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let wanted = |native: Native| match Owner::among(native.marks()).filter(|held| !held.is_nobody()) {
            held if held == found.owner || held == Some(Owner::Request(owner)) => Ok(native.marked([(Owner::KEY, Some(owner.to_string()))])),
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Foreign)),
        };
        self.update(&found.identity.immutable, wanted).await.map(|_| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, id) = (&found.identity.id, &found.identity.immutable);
        let changes = found.observed.required(name, spec, PROVIDER)?;
        let native = self.update(id, |live| changes.iter().try_fold(live, Native::merged)).await?;
        let record = async |retained: Retained| self.update(id, |live| Ok(live.marked(retained.marks()))).await.map(drop);
        let sweep = async |change: &BucketChange| match change {
            BucketChange::RetainVersions { days } => self.storage.retain_versions(name, *days, Retained::read(PROVIDER, native.marks())?, &record).await,
            _ => Ok(()),
        };
        in_turn(&changes, sweep).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": found.identity.immutable });
        match self.api.write::<IgnoredAny>(Method::POST, ["b2_delete_bucket"], &body).await {
            Err(error) if Code::of(&error) == Some(Code::BadBucketId) => Ok(None),
            answer => answer.map(|_| None),
        }
    }
}
