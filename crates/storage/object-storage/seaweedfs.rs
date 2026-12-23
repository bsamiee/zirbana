use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{IdentityCache, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule, TransitionDefaultMinimumObjectSize};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use url::form_urlencoded;
use validated::Validated;

use crate::buckets::ObjectLock;
use crate::buckets::access::{PolicyChange, decode, public_read_change};
use crate::buckets::lifecycle::{RuleChange, expiration_change};
use crate::capabilities::Capabilities;
use crate::client::{AccessKey, ObjectStorage, http_client};
use crate::errors::{Request, StorageError, has_code, read_error, write_error};
use crate::identities::{Identity, bucket_policy};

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
}

#[derive(Debug, Clone, Default)]
pub struct Tenant {
    pub bucket: Option<BucketConfiguration>,
    pub user: Option<Identity>,
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, strum::IntoStaticStr)]
pub enum TenantChange {
    CreateBucket { bucket: String },
    PutBucketVersioning { bucket: String },
    PutObjectLockConfiguration { bucket: String, retention_days: Option<u32> },
    PutBucketPolicy { bucket: String, policy: Value },
    DeleteBucketPolicy { bucket: String },
    PutBucketLifecycleConfiguration { bucket: String, lifecycle: BucketLifecycleConfiguration, minimum: Option<TransitionDefaultMinimumObjectSize> },
    DeleteBucketLifecycle { bucket: String },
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
            | Self::PutBucketPolicy { bucket, .. }
            | Self::DeleteBucketPolicy { bucket }
            | Self::PutBucketLifecycleConfiguration { bucket, .. }
            | Self::DeleteBucketLifecycle { bucket } => bucket,
            Self::CreateUser { user } | Self::CreateAccessKey { user } | Self::UpdateAccessKey { user, .. } | Self::PutUserPolicy { user, .. } | Self::ConfirmAccess { user } => user,
        }
    }
}

#[derive(Debug)]
pub struct TenantOutcome<'change> {
    pub completed: Vec<(&'change TenantChange, Option<String>)>,
    pub failed: Option<(&'change TenantChange, NEVec<StorageError>)>,
}

#[derive(Debug, Clone)]
pub struct Server {
    storage: ObjectStorage,
    iam: aws_sdk_iam::Client,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    #[must_use]
    pub fn new(s3: aws_sdk_s3::Client, iam: aws_sdk_iam::Client) -> Self {
        let region = s3.config().region().map(|region| region.as_ref().to_owned());
        Self { storage: ObjectStorage::new(s3, region, Capabilities::COMPATIBLE), iam }
    }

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
        let mut others = retire(Some(key)).peekable();
        let confirm = others.peek().map(|_| TenantChange::ConfirmAccess { user: name.to_owned() });
        Ok(iter::chain(bucket, configuration).chain(created).chain(keyed).chain(policed).chain(confirm).chain(others).collect())
    }
}

impl BucketConfiguration {
    fn changes(&self, bucket: &str, spec: Option<BucketSpec>, names: RuleNames<'_>) -> Validated<Vec<TenantChange>, StorageError> {
        let policy = public_read_change(self.policy.as_ref(), bucket, names.public_statement, spec.map(|wanted| wanted.public));
        let expiration_days = spec.and_then(|wanted| wanted.expiration_days);
        let locked = spec.is_some_and(|wanted| wanted.append_only);
        let retention = locked.then(|| expiration_days.map_or(MAXIMUM_RETENTION_DAYS, |days| days.get().min(MAXIMUM_RETENTION_DAYS)));
        let held = self.object_lock.days.filter(|_| self.object_lock.mode.as_deref() == Some(ObjectLockRetentionMode::Governance.as_str()));
        let versioned = (locked && !self.object_lock.enabled).then(|| TenantChange::PutBucketVersioning { bucket: bucket.to_owned() });
        let retained = (spec.is_some() && retention != held).then(|| TenantChange::PutObjectLockConfiguration { bucket: bucket.to_owned(), retention_days: retention });
        let deletes_replaced = spec.is_some() && (expiration_days.is_some() || !locked) && (locked || self.object_lock.enabled);
        let lifecycle = expiration_change(self.lifecycle.as_ref(), bucket, names.expiration_rule, expiration_days, deletes_replaced);
        let bucket = bucket.to_owned();
        Validated::from(policy).map2(Validated::from(lifecycle), |policy, lifecycle| {
            let policy = policy.map(|change| match change {
                PolicyChange::Put(document) => TenantChange::PutBucketPolicy { bucket: bucket.clone(), policy: document },
                PolicyChange::Delete => TenantChange::DeleteBucketPolicy { bucket: bucket.clone() },
            });
            let lifecycle = lifecycle.map(|change| match change {
                RuleChange::Put { rules, minimum } => TenantChange::PutBucketLifecycleConfiguration { bucket: bucket.clone(), lifecycle: rules, minimum },
                RuleChange::Delete => TenantChange::DeleteBucketLifecycle { bucket: bucket.clone() },
            });
            iter::chain(policy, versioned).chain(retained).chain(lifecycle).collect()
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
        let (policy, lifecycle, object_lock) = Box::pin(future::join3(self.storage.policy(name), self.storage.lifecycle(name), self.storage.object_lock(name))).await;
        Validated::from(policy).map3(Validated::from(lifecycle), Validated::from(object_lock), |policy, lifecycle, object_lock| {
            Some(BucketConfiguration { policy, lifecycle, object_lock: object_lock.unwrap_or_default() })
        })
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
        let incomplete = |field| move || StorageError::Incomplete { request: Request::new(OPERATION, name), field };
        let listed = self.iam.list_access_keys().user_name(name).into_paginator().items().send().try_collect().await.map_err(read_error(OPERATION, name))?;
        listed.into_iter().map(|metadata| Ok((metadata.access_key_id.ok_or_else(incomplete("AccessKeyId"))?, metadata.status.ok_or_else(incomplete("Status"))?))).collect()
    }

    async fn user_policy(&self, name: &str) -> Result<Option<Value>, StorageError> {
        const OPERATION: &str = "GetUserPolicy";
        let document = match self.iam.get_user_policy().user_name(name).policy_name(name).send().await {
            Ok(output) => output.policy_document,
            Err(error) if has_code(&error, "NoSuchEntity") => return Ok(None),
            Err(error) => return Err(read_error(OPERATION, name)(error)),
        };
        let trimmed = document.trim_start();
        let is_encoded = !trimmed.starts_with('{') && !trimmed.contains(['&', '=']);
        let decoded = is_encoded.then(|| form_urlencoded::parse(trimmed.as_bytes()).next().map(|(body, _)| body.into_owned())).flatten();
        decode(decoded.as_deref().unwrap_or(&document)).map(Some).map_err(|source| StorageError::Decode { request: Request::new(OPERATION, name), source })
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
                        Ok(id) => completed.push((change, id)),
                        Err(error) => return (subject, TenantOutcome { completed, failed: Some((change, NEVec::new(error))) }),
                    }
                }
                (subject, TenantOutcome { completed, failed: None })
            })
            .buffer_unordered(concurrency.get())
            .collect()
            .await
    }

    async fn apply_change<'credentials>(
        &self,
        change: &TenantChange,
        credential: &impl Fn(&str) -> Option<(&'credentials SecretString, &'credentials SecretString)>,
    ) -> Result<Option<String>, StorageError> {
        let (s3, iam, operation) = (&self.storage.s3, &self.iam, <&'static str>::from(change));
        let key = |user: &str| credential(user).ok_or_else(|| StorageError::Configuration { subject: user.to_owned(), reason: "no access key is recorded" });
        match change {
            TenantChange::CreateBucket { bucket } => {
                let request = s3.create_bucket().bucket(bucket).customize().config_override(aws_sdk_s3::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket))
            }
            TenantChange::PutBucketVersioning { bucket } => self.storage.set_versioning(bucket, true).await.map(|()| None),
            TenantChange::PutObjectLockConfiguration { bucket, retention_days } => {
                let retention = |days: u32| DefaultRetention::builder().mode(ObjectLockRetentionMode::Governance).days(days.cast_signed()).build();
                let rule = retention_days.map(|days| ObjectLockRule::builder().default_retention(retention(days)).build());
                let configuration = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build();
                let request = s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(configuration);
                request.send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket))
            }
            TenantChange::PutBucketPolicy { bucket, policy } =>
                s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket)),
            TenantChange::DeleteBucketPolicy { bucket } => s3.delete_bucket_policy().bucket(bucket).send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket)),
            TenantChange::PutBucketLifecycleConfiguration { bucket, lifecycle, minimum } => {
                let request = s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(lifecycle.clone());
                request.set_transition_default_minimum_object_size(minimum.clone()).send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket))
            }
            TenantChange::DeleteBucketLifecycle { bucket } => s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(|output| request_id(&output)).map_err(write_error(operation, bucket)),
            TenantChange::CreateUser { user } => {
                let request = iam.create_user().user_name(user).customize().config_override(aws_sdk_iam::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(|output| request_id(&output)).map_err(write_error(operation, user))
            }
            TenantChange::CreateAccessKey { user } => {
                let (id, secret) = key(user)?;
                self.create_access_key(user, id, secret).await
            }
            TenantChange::UpdateAccessKey { user, key: held, status } =>
                iam.update_access_key().user_name(user).access_key_id(held).status(status.clone()).send().await.map(|output| request_id(&output)).map_err(write_error(operation, user)),
            TenantChange::PutUserPolicy { user, policy } => {
                let request = iam.put_user_policy().user_name(user).policy_name(user).policy_document(policy.to_string());
                request.send().await.map(|output| request_id(&output)).map_err(write_error(operation, user))
            }
            TenantChange::ConfirmAccess { user } => {
                let (id, secret) = key(user)?;
                let access = AccessKey { id: id.expose_secret(), secret: secret.expose_secret(), session_token: None };
                let config = s3.config().to_builder().credentials_provider(access.credentials()).identity_cache(IdentityCache::no_cache()).build();
                let confirmed = aws_sdk_s3::Client::from_conf(config).list_objects_v2().bucket(user).max_keys(1).send().await;
                confirmed.map(|output| request_id(&output)).map_err(read_error(operation, user))
            }
        }
    }

    async fn create_access_key(&self, user: &str, id: &SecretString, secret: &SecretString) -> Result<Option<String>, StorageError> {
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
            .map(|_| request_id(&answer))
            .ok_or_else(|| StorageError::Incomplete { request: Request::new(OPERATION, user), field: "caller-specified active access key" })
    }
}

fn request_id(output: &impl RequestId) -> Option<String> { output.request_id().map(str::to_owned) }
