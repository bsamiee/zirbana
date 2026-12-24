use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{IdentityCache, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_types::SdkConfig;
use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use percent_encoding::percent_decode_str;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::form_urlencoded;
use validated::Validated;
use zirbana_accounts::{Provider, ProviderError};

use crate::buckets::access::decode;
use crate::buckets::{Bucket, BucketChange, BucketSpec};
use crate::client::{AccessKey, ObjectStorage, has_code, http_client};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::S3Compatible;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

#[derive(Debug, Default)]
pub struct Tenant {
    pub bucket: Option<Bucket>,
    pub user: Option<Identity>,
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq)]
pub enum TenantChange {
    CreateBucket { bucket: String },
    ChangeBucket { bucket: String, change: BucketChange },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    UpdateAccessKey { user: String, key: String, status: StatusType },
    PutUserPolicy { user: String, policy: Value },
    ConfirmAccess { user: String },
}

impl TenantChange {
    fn subject(&self) -> &str {
        match self {
            Self::CreateBucket { bucket } | Self::ChangeBucket { bucket, .. } => bucket,
            Self::CreateUser { user } | Self::CreateAccessKey { user } | Self::UpdateAccessKey { user, .. } | Self::PutUserPolicy { user, .. } | Self::ConfirmAccess { user } => user,
        }
    }
}

#[derive(Debug)]
pub struct TenantOutcome<'change> {
    pub completed: Vec<&'change TenantChange>,
    pub failed: Option<(&'change TenantChange, ProviderError)>,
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
    pub fn plan(&self, name: &str, desired: Option<(&str, BucketSpec)>) -> Result<Vec<TenantChange>, NEVec<ProviderError>> {
        let retire = |kept| {
            let active = self.user.iter().flat_map(|identity| &identity.keys).filter(move |&(key, status)| *status == StatusType::Active && Some(key.as_str()) != kept);
            active.map(move |(key, _)| TenantChange::UpdateAccessKey { user: name.to_owned(), key: key.clone(), status: StatusType::Inactive })
        };
        let configuration = self.bucket.as_ref().unwrap_or(&Bucket { .. }).changes(name, desired.map(|(_, spec)| spec), PROVIDER)?;
        let configuration = configuration.into_iter().map(|change| TenantChange::ChangeBucket { bucket: name.to_owned(), change });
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

// --- [OBSERVATION]

impl Server {
    pub async fn observe<'name>(&self, names: impl IntoIterator<Item = &'name str>, concurrency: NonZero<usize>) -> BTreeMap<&'name str, Result<Tenant, NEVec<ProviderError>>> {
        stream::iter(names)
            .map(async |name| {
                let (bucket, user) = future::join(self.storage.bucket(name), self.identity(name)).await;
                (name, Validated::from(bucket).map2(user, |bucket, user| Tenant { bucket: bucket.map(|found| found.observed), user }).ok())
            })
            .buffer_unordered(concurrency.get())
            .collect()
            .await
    }

    async fn identity(&self, name: &str) -> Validated<Option<Identity>, ProviderError> {
        match self.iam.get_user().user_name(name).send().await {
            Ok(_) => (),
            Err(error) if has_code(&error, "NoSuchEntity") => return Validated::Good(None),
            Err(error) => return Validated::fail(self.storage.read_error("find the user")(error)),
        }
        let (keys, policy) = future::join(self.access_keys(name), self.user_policy(name)).await;
        Validated::from(keys).map2(Validated::from(policy), |keys, policy| Some(Identity { keys, policy }))
    }

    async fn access_keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, ProviderError> {
        let incomplete = || ProviderError::incomplete(PROVIDER, format_args!("an access key of {name}"));
        let listed = self.iam.list_access_keys().user_name(name).into_paginator().items().send().try_collect().await.map_err(self.storage.read_error("list the user's access keys"))?;
        listed.into_iter().map(|metadata| Ok((metadata.access_key_id.ok_or_else(incomplete)?, metadata.status.ok_or_else(incomplete)?))).collect()
    }

    async fn user_policy(&self, name: &str) -> Result<Option<Value>, ProviderError> {
        const READ: &str = "read the user's policy";
        let document = match self.iam.get_user_policy().user_name(name).policy_name(name).send().await {
            Ok(output) => output.policy_document,
            Err(error) if has_code(&error, "NoSuchEntity") => return Ok(None),
            Err(error) => return Err(self.storage.read_error(READ)(error)),
        };
        let trimmed = document.trim_start();
        let decoded = (!trimmed.starts_with('{')).then(|| percent_decode_str(trimmed).decode_utf8()).transpose().map_err(ProviderError::sdk(PROVIDER, READ))?;
        decode(decoded.as_deref().unwrap_or(&document)).map(Some).map_err(ProviderError::sdk(PROVIDER, READ))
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

    async fn apply_change<'credentials>(&self, change: &TenantChange, credential: &impl Fn(&str) -> Option<(&'credentials SecretString, &'credentials SecretString)>) -> Result<(), ProviderError> {
        let (s3, iam) = (&self.storage.s3, &self.iam);
        let key = |user: &str| credential(user).ok_or_else(|| PROVIDER.refuse(user, "no access key is recorded"));
        match change {
            TenantChange::CreateBucket { bucket } => {
                let request = s3.create_bucket().bucket(bucket).customize().config_override(aws_sdk_s3::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(drop).map_err(self.storage.write_error("create the bucket"))
            }
            TenantChange::ChangeBucket { bucket, change } => self.storage.change_bucket(bucket, change).await,
            TenantChange::CreateUser { user } => {
                let request = iam.create_user().user_name(user).customize().config_override(aws_sdk_iam::config::Builder::new().retry_config(RetryConfig::disabled()));
                request.send().await.map(drop).map_err(self.storage.write_error("create the user"))
            }
            TenantChange::CreateAccessKey { user } => {
                let (id, secret) = key(user)?;
                self.create_access_key(user, id, secret).await
            }
            TenantChange::UpdateAccessKey { user, key: held, status } =>
                iam.update_access_key().user_name(user).access_key_id(held).status(status.clone()).send().await.map(drop).map_err(self.storage.write_error("change the access key")),
            TenantChange::PutUserPolicy { user, policy } => {
                let request = iam.put_user_policy().user_name(user).policy_name(user).policy_document(policy.to_string());
                request.send().await.map(drop).map_err(self.storage.write_error("write the user's policy"))
            }
            TenantChange::ConfirmAccess { user } => {
                let (id, secret) = key(user)?;
                let access = AccessKey { id: id.expose_secret(), secret: secret.expose_secret(), session_token: None };
                let config = s3.config().to_builder().credentials_provider(access.credentials()).identity_cache(IdentityCache::no_cache()).build();
                let confirmed = aws_sdk_s3::Client::from_conf(config).list_objects_v2().bucket(user).max_keys(1).send().await;
                confirmed.map(drop).map_err(self.storage.read_error("list the bucket with the new access key"))
            }
        }
    }

    async fn create_access_key(&self, user: &str, id: &SecretString, secret: &SecretString) -> Result<(), ProviderError> {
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
            .map_err(self.storage.write_error("create the access key"))?;
        answer
            .access_key()
            .filter(|issued| {
                issued.user_name() == user && issued.access_key_id() == id.expose_secret() && issued.secret_access_key() == secret.expose_secret() && issued.status() == &StatusType::Active
            })
            .map(drop)
            .ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the new access key of {user}")).unconfirmed())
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
