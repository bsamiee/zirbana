use core::iter;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketVersioningStatus, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    ObjectLockConfiguration, ObjectLockRetentionMode,
};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::http::{self, Response};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier};

use super::access::Access;
use super::lifecycle::{RULE, expiring};
use super::retention::{default_retention, enabled};
use super::{Bucket, BucketChange, BucketSpec, CONCURRENT_READS, Retained, is_made};
use crate::client::{AccessKey, AddressingStyle, ObjectStorage, settled};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Backblaze;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNT]

#[derive(Debug)]
pub struct Buckets {
    pub storage: ObjectStorage,
    api: http::Client,
    issuer: Issuer,
    token: Mutex<HeaderValue>,
    account: String,
    granted: Vec<Option<String>>,
}

impl Buckets {
    pub async fn open(key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let issuer = Issuer { id: key.id.to_owned(), secret: key.secret.into() };
        let authorization = issuer.issue().await?;
        let token = Mutex::new(authorization.header()?);
        let Authorization { account_id: account, api_info: ApiInfo { storage_api: StorageApi { native, s3, allowed } }, .. } = authorization;
        let region = s3.host_str().and_then(|host| host.strip_prefix("s3.")?.split_once('.')).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?.0;
        let storage = ObjectStorage::of(PROVIDER, s3.as_str(), region, key, AddressingStyle::Path);
        let api = http::Client::new(PROVIDER, http::client()?, native.join("b2api/v4/").map_err(ProviderError::sdk(PROVIDER, "address the API"))?)?;
        let granted = allowed.buckets.map_or_else(|| vec![None], |buckets| buckets.into_iter().map(|bucket| Some(bucket.id)).collect());
        Ok(Self { storage, api, issuer, token, account, granted })
    }
}

#[derive(Debug)]
struct Issuer {
    id: String,
    secret: SecretString,
}

impl Issuer {
    async fn issue(&self) -> Result<Authorization, ProviderError> {
        const AUTHORIZE: &str = "https://api.backblazeb2.com/b2api/v4/b2_authorize_account";
        http::read(PROVIDER, http::client()?.get(AUTHORIZE).basic_auth(&self.id, Some(self.secret.expose_secret()))).await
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

impl Authorization {
    fn header(&self) -> Result<HeaderValue, ProviderError> {
        let mut header = HeaderValue::from_str(self.token.expose_secret()).map_err(ProviderError::sdk(PROVIDER, "encode the authorization token"))?;
        header.set_sensitive(true);
        Ok(header)
    }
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
    BadAuthToken,
    BadBucketId,
    ExpiredAuthToken,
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

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Native {
    bucket_id: String,
    bucket_name: String,
    bucket_type: String,
    #[serde(default)]
    bucket_info: BTreeMap<String, String>,
    #[serde(default)]
    lifecycle_rules: Vec<NativeRule>,
    file_lock_configuration: Protected<FileLock>,
    default_server_side_encryption: Protected<Encryption>,
    revision: u64,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Protected<T> {
    value: Option<T>,
}

impl<T> Protected<T> {
    fn read(&self, bucket: &str) -> Result<&T, ProviderError> { self.value.as_ref().ok_or_else(|| PROVIDER.refuse(bucket, Refusal::State("the application key may not read the setting"))) }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Encryption {
    algorithm: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileLock {
    is_file_lock_enabled: bool,
    default_retention: NativeRetention,
}

impl FileLock {
    fn configuration(&self) -> Option<ObjectLockConfiguration> {
        let NativeRetention { mode, period } = &self.default_retention;
        let retention = mode.as_deref().zip(period.as_ref()).map(|(mode, Period { duration, unit })| {
            let retention = DefaultRetention::builder().mode(ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase()));
            match unit {
                Unit::Days => retention.days(*duration),
                Unit::Years => retention.years(*duration),
            }
            .build()
        });
        self.is_file_lock_enabled.then(|| enabled(retention))
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct NativeRetention {
    mode: Option<String>,
    period: Option<Period>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Period {
    duration: i32,
    unit: Unit,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Unit {
    Days,
    Years,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeRule {
    file_name_prefix: String,
    days_from_uploading_to_hiding: Option<i32>,
    days_from_hiding_to_deleting: Option<i32>,
    days_from_starting_to_canceling_unfinished_large_files: Option<i32>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl NativeRule {
    fn expires_bucket(&self) -> bool { self.file_name_prefix.is_empty() && self.days_from_uploading_to_hiding.or(self.days_from_hiding_to_deleting).is_some() }

    fn read(&self) -> Result<LifecycleRule, ProviderError> {
        let expiration = self.days_from_uploading_to_hiding.map(|days| LifecycleExpiration::builder().days(days).build());
        let replaced = self.days_from_hiding_to_deleting.map(|days| NoncurrentVersionExpiration::builder().noncurrent_days(days).build());
        let abandoned = self.days_from_starting_to_canceling_unfinished_large_files.map(|days| AbortIncompleteMultipartUpload::builder().days_after_initiation(days).build());
        let rule = LifecycleRule::builder().set_id(self.expires_bucket().then(|| RULE.to_owned())).status(ExpirationStatus::Enabled);
        let rule = rule.filter(LifecycleRuleFilter::builder().prefix(&self.file_name_prefix).build()).set_expiration(expiration).set_noncurrent_version_expiration(replaced);
        rule.set_abort_incomplete_multipart_upload(abandoned).build().map_err(ProviderError::sdk(PROVIDER, "read the bucket's lifecycle rules"))
    }

    fn of(rule: &LifecycleRule) -> Self {
        Self {
            file_name_prefix: rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(),
            days_from_uploading_to_hiding: rule.expiration().and_then(LifecycleExpiration::days),
            days_from_hiding_to_deleting: rule.noncurrent_version_expiration().and_then(NoncurrentVersionExpiration::noncurrent_days),
            days_from_starting_to_canceling_unfinished_large_files: rule.abort_incomplete_multipart_upload().and_then(AbortIncompleteMultipartUpload::days_after_initiation),
            others: Map::new(),
        }
    }
}

impl Native {
    fn is_public(&self) -> bool { self.bucket_type == "allPublic" }

    fn marks(&self) -> impl Iterator<Item = (&str, &str)> { self.bucket_info.iter().map(|(key, value)| (key.as_str(), value.as_str())) }

    fn owner(&self) -> Option<Owner> { Owner::among(self.marks()) }

    fn lifecycle(&self) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
        let rules = self.lifecycle_rules.iter().map(NativeRule::read).collect::<Result<Vec<_>, _>>()?;
        Ok((!rules.is_empty()).then(|| GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(rules)).build()))
    }

    fn marked(&self, stated: &[(&str, Option<String>)]) -> Vec<(&'static str, Value)> {
        let is_held = stated.iter().all(|(key, value)| self.bucket_info.get(*key) == value.as_ref());
        let others = self.marks().filter(|(held, _)| stated.iter().all(|(key, _)| held != key));
        let info = || others.chain(stated.iter().filter_map(|(key, value)| Some((*key, value.as_deref()?)))).collect();
        (!is_held).then(|| ("bucketInfo", info())).into_iter().collect()
    }

    fn merged(&self, change: &BucketChange) -> Result<Vec<(&'static str, Value)>, ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => {
                let bucket_type = if *is_public { "allPublic" } else { "allPrivate" };
                Ok((*is_public != self.is_public()).then(|| ("bucketType", json!(bucket_type))).into_iter().collect())
            }
            BucketChange::PutObjectLock { retention_days } => {
                let held = self.file_lock_configuration.read(&self.bucket_name)?;
                let lock = held.configuration();
                let restated = Retained::read(PROVIDER, self.marks())?.restated(lock.as_ref(), *retention_days);
                let stated = restated.map(|(default, retained)| {
                    let enabling = (retention_days.is_some() && !held.is_file_lock_enabled).then_some(("fileLockEnabled", json!(true)));
                    let mode = held.default_retention.mode.as_deref().unwrap_or("governance");
                    let retention = retention_days.map_or_else(|| json!({ "mode": null }), |days| json!({ "mode": mode, "period": { "duration": days, "unit": "days" } }));
                    let changed = (default.as_ref() != default_retention(lock.as_ref())).then_some(("defaultRetention", retention));
                    iter::chain(enabling, changed).chain(self.marked(&retained.marks()))
                });
                Ok(stated.into_iter().flatten().collect())
            }
            BucketChange::Expire { days, replaced_days } => {
                let stated = expiring(self.lifecycle()?.as_ref(), *days, *replaced_days, PROVIDER)?.map(|stated| {
                    let owned = stated.rules().iter().filter(|rule| rule.id() == Some(RULE)).map(NativeRule::of);
                    json!(self.lifecycle_rules.iter().filter(|rule| !rule.expires_bucket()).cloned().chain(owned).collect::<Vec<_>>())
                });
                Ok(stated.map(|rules| ("lifecycleRules", rules)).into_iter().collect())
            }
            BucketChange::RetainVersions { .. } => Ok(Vec::new()),
            BucketChange::PutVersioning(_) => Err(PROVIDER.refuse(&self.bucket_name, Refusal::Unsupported("B2 keeps the versions of every bucket"))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    fn observe(&self, native: Native) -> Observation<Bucket> {
        let name = &native.bucket_name;
        let observed = Bucket {
            access: Ok(Access::Switch(native.is_public())),
            versioning: Ok(Some(BucketVersioningStatus::Enabled)),
            lifecycle: native.lifecycle(),
            object_lock: native.file_lock_configuration.read(name).map(FileLock::configuration),
            retained: Retained::read(PROVIDER, native.marks()),
            encryption: native.default_server_side_encryption.read(name).map(|held| held.algorithm.iter().cloned().collect()),
            ..
        };
        let found = Observation::new(name, &native.bucket_id, native.owner(), true, observed);
        Observation { location: self.storage.location().clone(), revision: Some(native.revision.to_string()), name: Some(native.bucket_name), ..found }
    }

    async fn update(&self, id: &str, stated: impl Fn(&Native) -> Result<Vec<(&'static str, Value)>, ProviderError>) -> Result<(), ProviderError> {
        settled(
            async || self.native(id).await.map(|native| (native, Vec::new())),
            |(native, _): &(Native, Vec<(&'static str, Value)>)| {
                let fields = stated(native)?;
                Ok((!fields.is_empty()).then(|| (native.clone(), fields)))
            },
            async |(native, fields)| {
                let guard = [("accountId", json!(self.account)), ("bucketId", json!(id)), ("ifRevisionIs", json!(native.revision))];
                self.call("b2_update_bucket", false, &iter::chain(guard, fields).collect::<Value>()).await.map(drop)
            },
        )
        .await
    }

    async fn native(&self, id: &str) -> Result<Native, ProviderError> { self.natives(None, Some(id)).await?.pop().ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent)) }

    async fn natives(&self, name: Option<&str>, id: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Native>,
        }
        let body = http::stated(json!({ "accountId": self.account, "bucketTypes": ["all"], "bucketName": name, "bucketId": id }));
        match self.call("b2_list_buckets", true, &body).await.and_then(Response::decode::<Listing>) {
            Err(error) if Code::of(&error) == Some(Code::BadBucketId) => Ok(Vec::new()),
            listing => listing.map(|listing| listing.buckets),
        }
    }

    async fn call(&self, operation: &str, is_read: bool, body: &Value) -> Result<Response, ProviderError> {
        let attempt = async |token: HeaderValue| {
            let request = self.api.request(Method::POST, [operation])?.header(AUTHORIZATION, token).json(body);
            if is_read { self.api.query(request).await?.accepted() } else { self.api.send(request).await.and_then(Response::accepted).map_err(ProviderError::mutation) }
        };
        let held = self.token().clone();
        match attempt(held).await {
            Err(error) if matches!(Code::of(&error), Some(Code::BadAuthToken | Code::ExpiredAuthToken)) => {
                let issued = self.issuer.issue().await?.header()?;
                self.token().clone_from(&issued);
                attempt(issued).await
            }
            answer => answer,
        }
    }

    fn token(&self) -> MutexGuard<'_, HeaderValue> { self.token.lock().unwrap_or_else(PoisonError::into_inner) }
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

    async fn recover(&self, (name, _): &(&str, BucketSpec), _: Uuid) -> Result<Option<Observation<Bucket>>, ProviderError> { self.find(Lookup::Id(name)).await }

    async fn create(&self, (name, spec): (&str, BucketSpec), owner: Uuid) -> Result<Submission, ProviderError> {
        if !is_made(self, name, owner).await? {
            let info = json!({ (Owner::KEY): owner });
            let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": info, "fileLockEnabled": spec.append_only });
            self.call("b2_create_bucket", false, &body).await?;
        }
        Ok(Submission::new(name, None))
    }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let stated = |native: &Native| match native.owner() {
            held if held == found.owner || held == Some(Owner::Request(owner)) => Ok(native.marked(&[(Owner::KEY, Some(owner.to_string()))])),
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Foreign)),
        };
        self.update(&found.identity.immutable, stated).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, spec: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, id) = (&found.identity.id, &found.identity.immutable);
        let changes = found.observed.required(name, *spec, PROVIDER)?;
        self.update(id, |native| changes.iter().map(|change| native.merged(change)).flatten_ok().collect()).await?;
        for change in &changes {
            if let BucketChange::RetainVersions { days } = change {
                let held = Retained::read(PROVIDER, self.native(id).await?.marks())?;
                let record = async |retained: Retained| self.update(id, |native| Ok(native.marked(&retained.marks()))).await;
                self.storage.retain_versions(name, *days, held, record).await?;
            }
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": found.identity.immutable });
        match self.call("b2_delete_bucket", false, &body).await {
            Err(error) if Code::of(&error) == Some(Code::BadBucketId) => Ok(None),
            answer => answer.map(|_| None),
        }
    }
}
