use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{IdentityCache, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::ObjectLockRetentionMode;
use aws_types::SdkConfig;
use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use percent_encoding::percent_decode_str;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::form_urlencoded;
use validated::Validated;

use crate::buckets::ObjectLock;
use crate::buckets::access::{PolicyChange, decode, public_read_change};
use crate::buckets::lifecycle::{RuleChange, expiration_change};
use crate::client::{AccessKey, ObjectStorage, http_client};
use crate::errors::{StorageError, has_code, read_error, write_error};

mod retention;

// --- [VALUES] --------------------------------------------------------------------------

const MAXIMUM_RETENTION_DAYS: u32 = 36_500;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BucketSpec {
    pub public: bool,
    pub expiration_days: Option<NonZero<u32>>,
    pub append_only: bool,
}

impl BucketSpec {
    fn retention_days(self) -> Option<u32> { self.append_only.then(|| self.expiration_days.map_or(MAXIMUM_RETENTION_DAYS, |days| days.get().min(MAXIMUM_RETENTION_DAYS))) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleNames<'name> {
    pub public_statement: &'name str,
    pub expiration_rule: &'name str,
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct BucketConfiguration {
    pub policy: Option<Value>,
    pub lifecycle: Option<GetBucketLifecycleConfigurationOutput>,
    pub object_lock: ObjectLock,
    pub retained_days: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Tenant {
    pub bucket: Option<BucketConfiguration>,
    pub user: Option<Identity>,
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq)]
pub enum TenantChange {
    CreateBucket { bucket: String },
    PutBucketVersioning { bucket: String },
    PutObjectLockConfiguration { bucket: String, retention_days: Option<u32> },
    RetainVersions { bucket: String, days: u32 },
    ChangeBucketPolicy { bucket: String, change: PolicyChange },
    ChangeBucketLifecycle { bucket: String, change: RuleChange },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    UpdateAccessKey { user: String, key: String, status: StatusType },
    PutUserPolicy { user: String, policy: Value },
    ConfirmAccess { user: String },
}

impl TenantChange {
    fn subject(&self) -> &str {
        match self {
            Self::CreateBucket { bucket }
            | Self::PutBucketVersioning { bucket }
            | Self::PutObjectLockConfiguration { bucket, .. }
            | Self::RetainVersions { bucket, .. }
            | Self::ChangeBucketPolicy { bucket, .. }
            | Self::ChangeBucketLifecycle { bucket, .. } => bucket,
            Self::CreateUser { user } | Self::CreateAccessKey { user } | Self::UpdateAccessKey { user, .. } | Self::PutUserPolicy { user, .. } | Self::ConfirmAccess { user } => user,
        }
    }
}

#[derive(Debug)]
pub struct TenantOutcome<'change> {
    pub completed: Vec<&'change TenantChange>,
    pub failed: Option<(&'change TenantChange, StorageError)>,
}

#[derive(Debug, Clone)]
pub struct Server {
    storage: ObjectStorage,
    iam: aws_sdk_iam::Client,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    #[must_use]
    pub fn new(s3: aws_sdk_s3::Client, iam: aws_sdk_iam::Client) -> Self { Self { storage: s3.into(), iam } }

    #[must_use]
    pub fn connect(endpoint: &str, region: &str, administrator: AccessKey<'_>, timeout: Duration) -> Self {
        let shared = SdkConfig::builder()
            .http_client(http_client())
            .region(Region::new(region.to_owned()))
            .endpoint_url(endpoint.to_owned())
            .credentials_provider(SharedCredentialsProvider::new(administrator.credentials()))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .timeout_config(TimeoutConfig::builder().operation_timeout(timeout).build())
            .build();
        Self::new(aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()), aws_sdk_iam::Client::new(&shared))
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }
}

// --- [PLANNING]

impl Tenant {
    pub fn plan(&self, name: &str, desired: Option<(&str, BucketSpec)>, rules: RuleNames<'_>) -> Result<Vec<TenantChange>, NEVec<StorageError>> {
        let retire = |kept| {
            let active = self.user.iter().flat_map(|identity| &identity.keys).filter(move |&(key, status)| *status == StatusType::Active && Some(key.as_str()) != kept);
            active.map(move |(key, _)| TenantChange::UpdateAccessKey { user: name.to_owned(), key: key.clone(), status: StatusType::Inactive })
        };
        let configuration = self.bucket.as_ref().unwrap_or(&BucketConfiguration::default()).changes(name, desired.map(|(_, spec)| spec), rules).ok()?;
        let Some((key, spec)) = desired else { return Ok(retire(None).chain(configuration).collect()) };
        let identity = self.user.as_ref();
        let stated = bucket_policy(name, spec.append_only);
        let bucket = self.bucket.is_none().then(|| TenantChange::CreateBucket { bucket: name.to_owned() });
        let created = identity.is_none().then(|| TenantChange::CreateUser { user: name.to_owned() });
        let keyed = match identity.and_then(|held| held.keys.get(key)) {
            None => Some(TenantChange::CreateAccessKey { user: name.to_owned() }),
            Some(StatusType::Active) => None,
            Some(_) => Some(TenantChange::UpdateAccessKey { user: name.to_owned(), key: key.to_owned(), status: StatusType::Active }),
        };
        let policed = identity.is_none_or(|held| held.policy.as_ref() != Some(&stated)).then(|| TenantChange::PutUserPolicy { user: name.to_owned(), policy: stated });
        let (restrict, authorize) = match (spec.append_only, identity) {
            (true, Some(_)) => (policed, None),
            _ => (None, policed),
        };
        let mut others = retire(Some(key)).peekable();
        let confirm = others.peek().map(|_| TenantChange::ConfirmAccess { user: name.to_owned() });
        Ok(iter::chain(bucket, restrict).chain(configuration).chain(created).chain(keyed).chain(authorize).chain(confirm).chain(others).collect())
    }
}

impl BucketConfiguration {
    fn changes(&self, bucket: &str, spec: Option<BucketSpec>, names: RuleNames<'_>) -> Validated<Vec<TenantChange>, StorageError> {
        let policy = public_read_change(self.policy.as_ref(), bucket, names.public_statement, spec.map(|wanted| wanted.public));
        let expiration_days = spec.and_then(|wanted| wanted.expiration_days);
        let locked = spec.is_some_and(|wanted| wanted.append_only);
        let retention = spec.and_then(BucketSpec::retention_days);
        let held = &self.object_lock;
        let compliance = held.mode.as_deref() == Some(ObjectLockRetentionMode::Compliance.as_str());
        let change_default = match (retention, compliance) {
            (Some(days), true) => held.days.is_some_and(|held| held < days) || held.years.is_some_and(|years| years.saturating_mul(366) < days),
            (Some(days), false) => held.days != Some(days) || held.mode.as_deref() != Some(ObjectLockRetentionMode::Governance.as_str()),
            (None, _) => spec.is_some() && held.mode.as_deref() == Some(ObjectLockRetentionMode::Governance.as_str()),
        };
        let versioned = (locked && !self.object_lock.enabled).then(|| TenantChange::PutBucketVersioning { bucket: bucket.to_owned() });
        let retained = change_default.then(|| TenantChange::PutObjectLockConfiguration { bucket: bucket.to_owned(), retention_days: retention });
        let versions = retention.filter(|days| change_default || self.retained_days != Some(*days)).map(|days| TenantChange::RetainVersions { bucket: bucket.to_owned(), days });
        let noncurrent_days = match (spec, locked, self.object_lock.enabled) {
            (Some(_), true, _) => expiration_days,
            (Some(_), false, true) => Some(NonZero::<u32>::MIN),
            _ => None,
        };
        let lifecycle = expiration_change(self.lifecycle.as_ref(), bucket, names.expiration_rule, expiration_days, noncurrent_days);
        let bucket = bucket.to_owned();
        Validated::from(policy).map2(Validated::from(lifecycle), |policy, lifecycle| {
            let policy = policy.map(|change| TenantChange::ChangeBucketPolicy { bucket: bucket.clone(), change });
            let lifecycle = lifecycle.map(|change| TenantChange::ChangeBucketLifecycle { bucket: bucket.clone(), change });
            iter::chain(policy, versioned).chain(retained).chain(versions).chain(lifecycle).collect()
        })
    }
}

// --- [OBSERVATION]

impl Server {
    pub async fn observe<'name>(&self, names: impl IntoIterator<Item = &'name str>, concurrency: NonZero<usize>) -> BTreeMap<&'name str, Result<Tenant, NEVec<StorageError>>> {
        stream::iter(names)
            .map(async |name| {
                let (bucket, user) = future::join(self.bucket(name), self.identity(name)).await;
                (name, bucket.map2(user, |bucket, user| Tenant { bucket, user }).ok())
            })
            .buffer_unordered(concurrency.get())
            .collect()
            .await
    }

    async fn bucket(&self, name: &str) -> Validated<Option<BucketConfiguration>, StorageError> {
        match self.storage.s3.head_bucket().bucket(name).send().await {
            Ok(_) => (),
            Err(error) if error.as_service_error().is_some_and(aws_sdk_s3::operation::head_bucket::HeadBucketError::is_not_found) || has_code(&error, "NoSuchBucket") => return Validated::Good(None),
            Err(error) => return Validated::fail(read_error("HeadBucket", name)(error)),
        }
        let retention = async {
            let lock = self.storage.object_lock(name).await?;
            let days = if lock.enabled { self.storage.retained_days(name).await? } else { None };
            Ok::<_, StorageError>((lock, days))
        };
        let (policy, lifecycle, retention) = Box::pin(future::join3(self.storage.policy(name), self.storage.lifecycle(name), retention)).await;
        Validated::from(policy)
            .map3(Validated::from(lifecycle), Validated::from(retention), |policy, lifecycle, (object_lock, retained_days)| Some(BucketConfiguration { policy, lifecycle, object_lock, retained_days }))
    }

    async fn identity(&self, name: &str) -> Validated<Option<Identity>, StorageError> {
        match self.iam.get_user().user_name(name).send().await {
            Ok(_) => (),
            Err(error) if has_code(&error, "NoSuchEntity") => return Validated::Good(None),
            Err(error) => return Validated::fail(read_error("GetUser", name)(error)),
        }
        let (keys, policy) = future::join(self.access_keys(name), self.user_policy(name)).await;
        Validated::from(keys).map2(Validated::from(policy), |keys, policy| Some(Identity { keys, policy }))
    }

    async fn access_keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, StorageError> {
        const OPERATION: &str = "ListAccessKeys";
        let incomplete = |reason: &'static str| move || StorageError::unreadable(OPERATION, name, reason);
        let listed = self.iam.list_access_keys().user_name(name).into_paginator().items().send().try_collect().await.map_err(read_error(OPERATION, name))?;
        listed
            .into_iter()
            .map(|metadata| Ok((metadata.access_key_id.ok_or_else(incomplete("a key with no `AccessKeyId`"))?, metadata.status.ok_or_else(incomplete("a key with no `Status`"))?)))
            .collect()
    }

    async fn user_policy(&self, name: &str) -> Result<Option<Value>, StorageError> {
        const OPERATION: &str = "GetUserPolicy";
        let document = match self.iam.get_user_policy().user_name(name).policy_name(name).send().await {
            Ok(output) => output.policy_document,
            Err(error) if has_code(&error, "NoSuchEntity") => return Ok(None),
            Err(error) => return Err(read_error(OPERATION, name)(error)),
        };
        let trimmed = document.trim_start();
        let decoded = (!trimmed.starts_with('{')).then(|| percent_decode_str(trimmed).decode_utf8()).transpose().map_err(|error| StorageError::unreadable(OPERATION, name, error))?;
        decode(decoded.as_deref().unwrap_or(&document)).map(Some).map_err(|source| StorageError::unreadable(OPERATION, name, source))
    }
}

// --- [EXECUTION]

impl Server {
    pub async fn apply<'change, 'credentials>(
        &self,
        changes: &'change [TenantChange],
        credential: impl Fn(&str) -> Option<(&'credentials SecretString, &'credentials SecretString)>,
        concurrency: NonZero<usize>,
    ) -> BTreeMap<&'change str, TenantOutcome<'change>> {
        let mut grouped = BTreeMap::<&str, Vec<&TenantChange>>::new();
        changes.iter().for_each(|change| grouped.entry(change.subject()).or_default().push(change));
        stream::iter(grouped)
            .map(async |(subject, group)| {
                let mut completed = Vec::with_capacity(group.len());
                for change in group {
                    match self.apply_change(change, &credential).await {
                        Ok(()) => completed.push(change),
                        Err(error) => return (subject, TenantOutcome { completed, failed: Some((change, error)) }),
                    }
                }
                (subject, TenantOutcome { completed, failed: None })
            })
            .buffer_unordered(concurrency.get())
            .collect()
            .await
    }

    async fn apply_change<'credentials>(&self, change: &TenantChange, credential: &impl Fn(&str) -> Option<(&'credentials SecretString, &'credentials SecretString)>) -> Result<(), StorageError> {
        let (s3, iam) = (&self.storage.s3, &self.iam);
        let key = |user: &str| credential(user).ok_or_else(|| StorageError::Refused { subject: user.to_owned(), reason: "no access key is recorded" });
        match change {
            TenantChange::CreateBucket { bucket } => {
                let request = s3.create_bucket().bucket(bucket).customize().config_override(aws_sdk_s3::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(drop).map_err(write_error("CreateBucket", bucket))
            }
            TenantChange::PutBucketVersioning { bucket } => self.storage.set_versioning(bucket, true).await,
            TenantChange::PutObjectLockConfiguration { bucket, retention_days } => self.storage.set_default_retention(bucket, *retention_days).await,
            TenantChange::RetainVersions { bucket, days } => self.storage.retain_versions(bucket, *days).await,
            TenantChange::ChangeBucketPolicy { bucket, change } => self.storage.change_policy(bucket, change).await,
            TenantChange::ChangeBucketLifecycle { bucket, change } => self.storage.change_lifecycle(bucket, change).await,
            TenantChange::CreateUser { user } => {
                let request = iam.create_user().user_name(user).customize().config_override(aws_sdk_iam::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(drop).map_err(write_error("CreateUser", user))
            }
            TenantChange::CreateAccessKey { user } => {
                let (id, secret) = key(user)?;
                self.create_access_key(user, id, secret).await
            }
            TenantChange::UpdateAccessKey { user, key: held, status } =>
                iam.update_access_key().user_name(user).access_key_id(held).status(status.clone()).send().await.map(drop).map_err(write_error("UpdateAccessKey", user)),
            TenantChange::PutUserPolicy { user, policy } => {
                let request = iam.put_user_policy().user_name(user).policy_name(user).policy_document(policy.to_string());
                request.send().await.map(drop).map_err(write_error("PutUserPolicy", user))
            }
            TenantChange::ConfirmAccess { user } => {
                let (id, secret) = key(user)?;
                let access = AccessKey { id: id.expose_secret(), secret: secret.expose_secret(), session_token: None };
                let config = s3.config().to_builder().credentials_provider(access.credentials()).identity_cache(IdentityCache::no_cache()).build();
                let confirmed = aws_sdk_s3::Client::from_conf(config).list_objects_v2().bucket(user).max_keys(1).send().await;
                confirmed.map(drop).map_err(read_error("ListObjectsV2 with the new access key", user))
            }
        }
    }

    async fn create_access_key(&self, user: &str, id: &SecretString, secret: &SecretString) -> Result<(), StorageError> {
        const OPERATION: &str = "CreateAccessKey";
        let suffix = form_urlencoded::Serializer::new(String::new()).append_pair("AccessKeyId", id.expose_secret()).append_pair("SecretAccessKey", secret.expose_secret()).finish();
        let answer = self
            .iam
            .create_access_key()
            .user_name(user)
            .customize()
            .config_override(aws_sdk_iam::config::Builder::new().retry_config(RetryConfig::disabled()))
            .map_request(move |mut request| {
                let body = request.body().bytes().ok_or_else(|| aws_sdk_iam::error::BuildError::missing_field("body", "the IAM request must contain the encoded user name"))?;
                let written = [body, b"&", suffix.as_bytes()].concat();
                request.headers_mut().insert("content-length", written.len().to_string());
                *request.body_mut() = written.into();
                Ok::<_, aws_sdk_iam::error::BuildError>(request)
            })
            .send()
            .await
            .map_err(write_error(OPERATION, user))?;
        answer
            .access_key()
            .filter(|issued| {
                issued.user_name() == user && issued.access_key_id() == id.expose_secret() && issued.secret_access_key() == secret.expose_secret() && issued.status() == &StatusType::Active
            })
            .map(drop)
            .ok_or_else(|| StorageError::unreadable(OPERATION, user, "no active key with the requested values"))
    }
}

fn bucket_policy(bucket: &str, append_only: bool) -> Value {
    let actions: &[&str] = if append_only {
        &["s3:GetObject", "s3:PutObject", "s3:ListBucket"]
    } else {
        &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"]
    };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}
