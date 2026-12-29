use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_s3::types::{BucketVersioningStatus, CorsRule, DefaultRetention, LifecycleRule, ObjectLockRetentionMode};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::http::{self, Grant, Issuer};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier};

use super::{Bucket, BucketChange, CONCURRENT_READS, Capabilities, Enforcement, ObjectLock, RetentionState, Versioning, access::Access, apply_in_order, cors, has_owned_bucket, lifecycle};
use crate::endpoint::Endpoint;
use crate::objects::ObjectProperty;
use crate::s3::ObjectStorage;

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
    pub const CAPABILITIES: Capabilities = Capabilities {
        versioning: Versioning::Always,
        longest_retention_days: 3_000,
        conditional_writes: Enforcement::Unsupported,
        conditional_deletes: Enforcement::Unsupported,
        missing_properties: &[ObjectProperty::Tags, ObjectProperty::EventHold],
        ..
    };

    pub async fn open(key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let issuer = Authorizer { api: http::Client::hosted(PROVIDER, "https://api.backblazeb2.com/b2api/v4/")?, id: key.id.to_owned(), secret: key.secret.into() };
        let Authorization { account_id: account, token, api_info: ApiInfo { storage_api: StorageApi { native, s3, allowed } } } = issuer.authorize().await?;
        let region = s3.host_str().and_then(|host| host.strip_prefix("s3.")?.split_once('.')).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?.0;
        let storage = ObjectStorage::from_endpoint(PROVIDER, Self::CAPABILITIES, &Endpoint::compatible(s3.as_str(), region), key);
        let api = http::Client::new(PROVIDER, http::client()?, native.join("b2api/v4/").map_err(ProviderError::sdk(PROVIDER, "address the API"))?)?
            .authorized("", token.expose_secret())?
            .issued(Arc::new(issuer));
        let granted = allowed.buckets.map_or_else(|| vec![None], |buckets| buckets.into_iter().map(|bucket| Some(bucket.id)).collect());
        Ok(Self { storage, api, account, granted })
    }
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BucketRecord {
    bucket_id: String,
    bucket_name: String,
    bucket_type: String,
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
    fn read(&self) -> Option<ObjectLock> {
        let default_retention = self.default_retention.mode.as_deref().zip(self.default_retention.period).map(|(mode, period)| {
            let (days, years) = match period {
                Period::Days(days) => (Some(days), None),
                Period::Years(years) => (None, Some(years)),
            };
            DefaultRetention::builder().mode(ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase())).set_days(days).set_years(years).build()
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
    abandoned_days: Option<i32>,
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
    fn marks(&self) -> impl Iterator<Item = (&str, &str)> { self.bucket_info.iter().map(|(key, value)| (key.as_str(), value.as_str())) }

    fn marked(self, stated: impl IntoIterator<Item = (&'static str, Option<String>)>) -> Self {
        let held = self.bucket_info.into_iter().map(|(key, value)| (key, Some(value)));
        let marks = held.chain(stated.into_iter().map(|(key, value)| (key.to_owned(), value))).collect::<BTreeMap<_, _>>();
        Self { bucket_info: marks.into_iter().filter_map(|(key, value)| Some((key, value?))).collect(), ..self }
    }

    fn owns(&self, rule: &LifecycleRuleRecord) -> bool {
        let recorded = self.bucket_info.get(EXPIRATION).and_then(|text| http::parse::<LifecycleRuleRecord>(text.as_bytes()).ok());
        recorded == Some(LifecycleRuleRecord { others: Map::new(), ..rule.clone() })
    }

    fn lifecycle(&self) -> Result<Vec<LifecycleRule>, ProviderError> {
        let rules = self.lifecycle_rules.iter().map(|rule| {
            let counts = [rule.days.map(NonZero::get), rule.replaced_days.map(NonZero::get), rule.abandoned_days];
            lifecycle::rule(self.owns(rule).then_some(lifecycle::RULE), &rule.prefix, counts)
        });
        rules.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read the bucket's lifecycle rules"))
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
                let lock = self.file_lock_configuration.read(&self.bucket_name)?.read();
                let Some((stated, retained)) = RetentionState::from_metadata(PROVIDER, self.marks())?.default_retention_update(lock.as_ref(), *retention_days) else { return Ok(self) };
                let default_retention = stated.map_or_default(DefaultFileRetention::from);
                let value = Some(FileLock { is_file_lock_enabled: lock.is_some() || retention_days.is_some(), default_retention });
                Ok(Self { file_lock_configuration: Protected { value }, ..self }.marked(retained.metadata()))
            }
            BucketChange::Expire { days, replaced_days } => {
                let abandoned_days = Some(lifecycle::ABANDONED_UPLOAD_DAYS);
                let stated = days.or(*replaced_days).map(|_| LifecycleRuleRecord { days: *days, replaced_days: *replaced_days, abandoned_days, ..LifecycleRuleRecord::default() });
                let mark = stated.as_ref().map(|rule| json!(rule).to_string());
                let lifecycle_rules = self.lifecycle_rules.iter().filter(|rule| !self.owns(rule)).cloned().chain(stated).collect();
                Ok(Self { lifecycle_rules, ..self }.marked([(EXPIRATION, mark)]))
            }
            BucketChange::AllowOrigins(origins) => {
                let stated = cors::browser_rule(origins).map_err(|refusal| PROVIDER.refuse(&self.bucket_name, refusal))?.map(CorsRuleRecord::from);
                let cors_rules = self.cors_rules.into_iter().filter(|rule| rule.cors_rule_name != cors::RULE).chain(stated).collect();
                Ok(Self { cors_rules, ..self })
            }
            BucketChange::RetainVersions { .. } | BucketChange::PutVersioning(_) => Ok(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    fn observe(&self, native: BucketRecord) -> Observation<Bucket> {
        let name = &native.bucket_name;
        let observed = Bucket {
            access: Ok(Access::Switch(native.bucket_type == "allPublic")),
            versioning: Ok(Some(BucketVersioningStatus::Enabled)),
            lifecycle: native.lifecycle(),
            cors: native.cors_rules.iter().map(CorsRuleRecord::read).collect(),
            object_lock: native.file_lock_configuration.read(name).map(FileLock::read),
            retention: RetentionState::from_metadata(PROVIDER, native.marks()),
            encryption: native.default_server_side_encryption.read(name).map(|held| held.algorithm.iter().cloned().collect()),
            ..
        };
        let found = Observation::new(name, &native.bucket_id, Owner::among(native.marks()), true, observed);
        Observation { location: self.storage.location().clone(), revision: Some(native.revision.to_string()), name: Some(native.bucket_name), ..found }
    }

    async fn update(&self, id: &str, wanted: impl Fn(BucketRecord) -> Result<BucketRecord, ProviderError>) -> Result<BucketRecord, ProviderError> {
        let mut refused = BTreeSet::new();
        loop {
            let held = self.list_buckets(None, Some(id)).await?.pop().ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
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

    async fn list_buckets(&self, name: Option<&str>, id: Option<&str>) -> Result<Vec<BucketRecord>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<BucketRecord>,
        }
        let body = http::omit_nulls(json!({ "accountId": self.account, "bucketTypes": ["all"], "bucketName": name, "bucketId": id }));
        match self.api.ask::<Listing>(["b2_list_buckets"], &body).await {
            Err(error) if has_code(&error, "bad_bucket_id") => Ok(Vec::new()),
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
    fn capabilities(&self) -> Capabilities { Self::CAPABILITIES }

    fn list(&self) -> Discovery<'_, Bucket> {
        let listed = stream::iter(self.granted.clone()).map(async |id| self.list_buckets(None, id.as_deref()).await).buffered(CONCURRENT_READS);
        listed.map_ok(|buckets| stream::iter(buckets.into_iter().map(|native| Ok(self.observe(native))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.list_buckets(Some(name), None).await.map(|mut found| found.pop().map(|native| self.observe(native))),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, (name, _): &<Bucket as Resource>::Request<'_>, _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): <Bucket as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (spec.append_only || spec.versioned != Some(false)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the store keeps the versions of every bucket")))?;
        let info = json!({ (Owner::KEY): owner });
        let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": info, "fileLockEnabled": spec.append_only });
        match self.api.write::<IgnoredAny>(Method::POST, ["b2_create_bucket"], &body).await {
            Err(error) if has_code(&error, "duplicate_bucket_name") && has_owned_bucket(self, name, owner).await? => Ok(Submission::new(name, None)),
            answer => answer.map(|_| Submission::new(name, None)),
        }
    }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let wanted = |native: BucketRecord| match Owner::among(native.marks()) {
            held if held == found.owner || held == Some(Owner::Request(owner)) => Ok(native.marked([(Owner::KEY, Some(owner.to_string()))])),
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Foreign)),
        };
        self.update(&found.identity.immutable, wanted).await.map(|_| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, id) = (&found.identity.id, &found.identity.immutable);
        let changes = found.observed.required(name, spec, PROVIDER, Self::CAPABILITIES)?;
        let native = self.update(id, |live| changes.iter().try_fold(live, BucketRecord::merged)).await?;
        let retain = async |change: &BucketChange| match change {
            BucketChange::RetainVersions { days } => {
                let (retained, outcome) = self.storage.retain_versions(name, *days, RetentionState::from_metadata(PROVIDER, native.marks())?).await?;
                self.update(id, |live| Ok(live.marked(retained.metadata()))).await?;
                outcome
            }
            _ => Ok(()),
        };
        apply_in_order(&changes, retain).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": found.identity.immutable });
        match self.api.write::<IgnoredAny>(Method::POST, ["b2_delete_bucket"], &body).await {
            Err(error) if has_code(&error, "bad_bucket_id") => Ok(None),
            answer => answer.map(|_| None),
        }
    }
}

fn has_code(error: &ProviderError, code: &str) -> bool {
    #[derive(Deserialize)]
    struct Fault {
        code: String,
    }
    matches!(error, ProviderError::Answered { body, .. } if http::parse::<Fault>(body.as_bytes()).is_ok_and(|fault| fault.code == code))
}
