use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketVersioningStatus, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule,
};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use reqwest::header::AUTHORIZATION;
use secrecy::{ExposeSecret, SecretString};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::http::{self, Response};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Resource, Scope, Submission, Supplier};

use super::access::Access;
use super::lifecycle::{RULE, RuleChange};
use super::{Bucket, BucketChange, BucketSpec, RETAINED_DAYS, planned};
use crate::client::{AccessKey, AddressingStyle, ObjectStorage};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Backblaze;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Buckets {
    api: http::Client,
    token: SecretString,
    account: String,
    storage: ObjectStorage,
}

impl Buckets {
    pub async fn connect(key: AccessKey<'_>) -> Result<Self, ProviderError> {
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
        }
        const AUTHORIZE: &str = "https://api.backblazeb2.com/b2api/v4/b2_authorize_account";
        let request = http::client()?.get(AUTHORIZE).basic_auth(key.id, Some(key.secret));
        let Authorization { account_id, token, api_info: ApiInfo { storage_api: StorageApi { native, s3 } } } = http::read(PROVIDER, request).await?;
        let region = s3.host_str().and_then(|host| host.split('.').nth(1)).ok_or_else(|| PROVIDER.refuse(&s3, "the endpoint names no region"))?;
        let endpoint = native.join("b2api/v4/").map_err(ProviderError::sdk(PROVIDER, "address the API"))?;
        let storage = ObjectStorage::of(PROVIDER, s3.as_str(), region, key, AddressingStyle::Path);
        Ok(Self { api: http::Client::new(PROVIDER, http::client()?, endpoint)?, token, account: account_id, storage })
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }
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
        let listed = stream::once(self.natives(None));
        listed.map_ok(|natives| stream::iter(natives.into_iter().map(|native| self.observe(&native)))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Bucket>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => self.natives(Some(name)).await?.first().map(|native| self.observe(native)).transpose(),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, (name, spec): (&str, BucketSpec), owner: Uuid) -> Result<Submission, ProviderError> {
        match self.find(Lookup::Id(name)).await? {
            Some(found) if found.is_owned_by(owner) => Ok(Submission::new(name, None)),
            Some(_) => Err(PROVIDER.refuse(name, Refusal::State("the account already has a bucket with the name"))),
            None => {
                let body = json!({ "accountId": self.account, "bucketName": name, "bucketType": "allPrivate", "bucketInfo": { (Owner::KEY): owner }, "fileLockEnabled": spec.append_only });
                self.call::<IgnoredAny>("b2_create_bucket", &body).await.map(|_| Submission::new(name, None)).map_err(ProviderError::mutation)
            }
        }
    }

    async fn mark(&self, found: &Observation<Bucket>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.record(&found.identity.id, Owner::KEY, Some(owner.to_string()), json!({})).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<Bucket>, change: &<Bucket as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        for step in planned(found, *change, PROVIDER)? {
            self.change_bucket(&found.identity.id, &step).await?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Bucket>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "accountId": self.account, "bucketId": found.identity.immutable });
        self.call::<IgnoredAny>("b2_delete_bucket", &body).await.map(|_| None).map_err(ProviderError::mutation)
    }
}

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
    file_lock_configuration: Protected<FileLock>,
    default_server_side_encryption: Option<Protected<Encryption>>,
    revision: u64,
}

#[derive(Deserialize)]
struct Protected<T> {
    value: Option<T>,
}

#[derive(Deserialize)]
struct Encryption {
    algorithm: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileLock {
    is_file_lock_enabled: bool,
    default_retention: NativeRetention,
}

#[derive(Deserialize)]
struct NativeRetention {
    mode: Option<String>,
    period: Option<Period>,
}

#[derive(Deserialize)]
struct Period {
    duration: i32,
    unit: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeRule {
    file_name_prefix: String,
    days_from_uploading_to_hiding: Option<i32>,
    days_from_hiding_to_deleting: Option<i32>,
    days_from_starting_to_canceling_unfinished_large_files: Option<i32>,
}

impl NativeRule {
    fn read(&self) -> Result<LifecycleRule, ProviderError> {
        let Self { file_name_prefix: prefix, days_from_uploading_to_hiding, days_from_hiding_to_deleting, days_from_starting_to_canceling_unfinished_large_files } = self;
        let rule = LifecycleRule::builder().id(if prefix.is_empty() { RULE } else { prefix }).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build());
        rule.set_expiration(days_from_uploading_to_hiding.map(|days| LifecycleExpiration::builder().days(days).build()))
            .set_noncurrent_version_expiration(days_from_hiding_to_deleting.map(|days| NoncurrentVersionExpiration::builder().noncurrent_days(days).build()))
            .set_abort_incomplete_multipart_upload(days_from_starting_to_canceling_unfinished_large_files.map(|days| AbortIncompleteMultipartUpload::builder().days_after_initiation(days).build()))
            .build()
            .map_err(ProviderError::sdk(PROVIDER, "read the bucket's lifecycle rules"))
    }

    fn of(rule: &LifecycleRule) -> Self {
        Self {
            file_name_prefix: rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(),
            days_from_uploading_to_hiding: rule.expiration().and_then(LifecycleExpiration::days),
            days_from_hiding_to_deleting: rule.noncurrent_version_expiration().and_then(NoncurrentVersionExpiration::noncurrent_days),
            days_from_starting_to_canceling_unfinished_large_files: rule.abort_incomplete_multipart_upload().and_then(AbortIncompleteMultipartUpload::days_after_initiation),
        }
    }
}

impl FileLock {
    fn configuration(&self) -> Option<ObjectLockConfiguration> {
        let retention = self.default_retention.mode.as_deref().zip(self.default_retention.period.as_ref()).map(|(mode, Period { duration, unit })| {
            let retention = DefaultRetention::builder().mode(ObjectLockRetentionMode::from(&*mode.to_ascii_uppercase()));
            if unit == "years" { retention.years(*duration) } else { retention.days(*duration) }.build()
        });
        let rule = retention.map(|retention| ObjectLockRule::builder().default_retention(retention).build());
        self.is_file_lock_enabled.then(|| ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Buckets {
    pub async fn change_bucket(&self, name: &str, change: &BucketChange) -> Result<(), ProviderError> {
        match change {
            BucketChange::SetPublic(is_public) => self.update(name, json!({ "bucketType": if *is_public { "allPublic" } else { "allPrivate" } })).await,
            BucketChange::PutObjectLock { retention_days } => {
                let retention = retention_days.map_or_else(|| json!({ "mode": null }), |days| json!({ "mode": "governance", "period": { "duration": days, "unit": "days" } }));
                self.record(name, RETAINED_DAYS, None, json!({ "fileLockEnabled": true, "defaultRetention": retention })).await
            }
            BucketChange::RetainVersions { days } => {
                self.storage.retain_versions(name, *days).await?;
                self.record(name, RETAINED_DAYS, Some(days.to_string()), json!({})).await
            }
            BucketChange::ChangeLifecycle(RuleChange::Put { rules, .. }) => self.update(name, json!({ "lifecycleRules": rules.rules().iter().map(NativeRule::of).collect::<Vec<_>>() })).await,
            BucketChange::ChangeLifecycle(RuleChange::Delete) => self.update(name, json!({ "lifecycleRules": [] })).await,
            BucketChange::PutPublicAccessBlock(_) | BucketChange::ChangePolicy(_) | BucketChange::PutVersioning(_) => Err(PROVIDER.refuse(name, Refusal::Unsupported("B2 has no such setting"))),
        }
    }

    fn observe(&self, native: &Native) -> Result<Observation<Bucket>, ProviderError> {
        let Native { bucket_id, bucket_name, bucket_type, bucket_info, lifecycle_rules, file_lock_configuration, default_server_side_encryption, revision } = native;
        let rules = lifecycle_rules.iter().map(NativeRule::read).collect::<Result<Vec<_>, _>>()?;
        let retained_days = bucket_info.get(RETAINED_DAYS).map(|days| days.parse()).transpose().map_err(ProviderError::sdk(PROVIDER, "read the retention recorded in the bucket info"));
        let hidden = || PROVIDER.refuse(bucket_name, Refusal::State("the application key may not read its object lock"));
        let encryption = default_server_side_encryption.iter().filter_map(|held| held.value.as_ref()?.algorithm.clone()).collect();
        let observed = Bucket {
            access: Ok(Access::Switch(bucket_type == "allPublic")),
            versioning: Ok(Some(BucketVersioningStatus::Enabled)),
            lifecycle: Ok((!rules.is_empty()).then(|| GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(rules)).build())),
            object_lock: file_lock_configuration.value.as_ref().map(FileLock::configuration).ok_or_else(hidden),
            retained_days,
            encryption: Ok(encryption),
            ..
        };
        let owner = Owner::among(bucket_info.iter().map(|(key, value)| (key.as_str(), value.as_str())));
        let found = Observation::new(bucket_name, bucket_id, owner, true, observed);
        Ok(Observation { name: Some(bucket_name.clone()), location: self.storage.location.clone(), revision: Some(revision.to_string()), ..found })
    }

    async fn natives(&self, name: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            buckets: Vec<Native>,
        }
        self.call::<Listing>("b2_list_buckets", &json!({ "accountId": self.account, "bucketName": name })).await.map(|listing| listing.buckets)
    }

    async fn native(&self, name: &str) -> Result<Native, ProviderError> { self.natives(Some(name)).await?.into_iter().next().ok_or_else(|| PROVIDER.refuse(name, Refusal::Absent)) }

    async fn record(&self, name: &str, key: &str, value: Option<String>, settings: Value) -> Result<(), ProviderError> {
        let native = self.native(name).await?;
        let info = native.bucket_info.iter().filter(|(held, _)| *held != key).map(|(held, text)| (held.clone(), text.clone())).chain(value.map(|value| (key.to_owned(), value)));
        self.submit(&native, json!({ "bucketInfo": info.collect::<BTreeMap<_, _>>() }), settings).await
    }

    async fn update(&self, name: &str, settings: Value) -> Result<(), ProviderError> { self.submit(&self.native(name).await?, settings, json!({})).await }

    async fn submit(&self, native: &Native, settings: Value, others: Value) -> Result<(), ProviderError> {
        let target = json!({ "accountId": self.account, "bucketId": native.bucket_id, "ifRevisionIs": native.revision });
        let fields = [target, settings, others].into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
        self.call::<IgnoredAny>("b2_update_bucket", &fields.flatten().collect::<Value>()).await.map(drop).map_err(ProviderError::mutation)
    }

    async fn call<T>(&self, operation: &str, body: &Value) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.api.send(self.api.request(Method::POST, [operation])?.header(AUTHORIZATION, self.token.expose_secret()).json(body)).await.and_then(Response::decode)
    }
}
