use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::config::interceptors::InterceptorContext;
use aws_sdk_s3::config::retry::{ClassifyRetry, RetryAction};
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_smithy_http_client::tls::Provider as TlsProvider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use futures::{StreamExt, TryStreamExt, future, stream};
use http::StatusCode;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;
use zirbana_accounts::aws_sdk::ThrottledAlone;
use zirbana_accounts::http::parse;
use zirbana_accounts::{Provider, ProviderError};

use crate::buckets::{Bucket, BucketChange, BucketSpec};
use crate::client::{AccessKey, ObjectStorage, compatible, has_code};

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

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tenancy<'name> {
    pub user: &'name str,
    pub bucket: &'name str,
}

impl<'name> From<&'name str> for Tenancy<'name> {
    fn from(name: &'name str) -> Self { Self { user: name, bucket: name } }
}

#[derive(Debug, Clone, Copy)]
pub struct Grant<'request> {
    pub key: AccessKey<'request>,
    pub former: Option<&'request str> = None,
    pub spec: BucketSpec,
    pub is_read: bool = false,
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TenantChange<'grant> {
    CreateBucket,
    ChangeBucket(BucketChange),
    CreateUser,
    PutUserPolicy(Value),
    CreateAccessKey(AccessKey<'grant>),
    ActivateAccessKey(&'grant str),
    ConfirmAccess(AccessKey<'grant>),
    DeleteAccessKey(String),
    DeleteUser,
}

#[derive(Debug, Clone)]
pub struct Server {
    storage: ObjectStorage,
    iam: aws_sdk_iam::Client,
}

#[derive(Debug)]
struct KeyNotLoaded;

impl ClassifyRetry for KeyNotLoaded {
    fn classify_retry(&self, context: &InterceptorContext) -> RetryAction {
        let refused = context.response().filter(|answer| answer.status().as_u16() == StatusCode::FORBIDDEN.as_u16());
        refused.map_or(RetryAction::NoActionIndicated, |_| RetryAction::throttling_error())
    }

    fn name(&self) -> &'static str { "KeyNotLoaded" }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn healthcheck(port: NonZero<u16>) -> NEVec<String> {
    let address = format!("http://{}:{port}/healthz", Ipv4Addr::LOCALHOST);
    ["curl", "--fail", "--silent", "--show-error", address.as_str()].map(str::to_owned).into_nonempty_vec()
}

impl Server {
    #[must_use]
    pub fn new(s3: aws_sdk_s3::Client, iam: aws_sdk_iam::Client) -> Self { Self { storage: s3.into(), iam } }

    #[must_use]
    pub fn connect(endpoint: &str, region: &str, administrator: AccessKey<'_>, timeout: Duration) -> Self {
        let direct = aws_smithy_http_client::Builder::new().tls_provider(TlsProvider::Rustls(CryptoMode::AwsLc)).build_https();
        let timeout = TimeoutConfig::builder().operation_timeout(timeout).build();
        let shared = compatible(endpoint, region, administrator).http_client(direct).timeout_config(timeout).build();
        Self::new(aws_sdk_s3::Client::from_conf(Builder::from(&shared).force_path_style(true).build()), aws_sdk_iam::Client::new(&shared))
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }
}

// --- [PLANNING]

impl Tenant {
    pub fn plan<'grant>(&self, Tenancy { bucket, .. }: Tenancy<'_>, desired: Option<Grant<'grant>>) -> Result<Vec<TenantChange<'grant>>, NEVec<ProviderError>> {
        let settings = match desired {
            Some(Grant { is_read: true, .. }) => Vec::new(),
            _ => self.bucket.as_ref().unwrap_or(&Bucket { .. }).changes(bucket, desired.map(|grant| grant.spec), PROVIDER)?,
        };
        let settings = settings.into_iter().map(TenantChange::ChangeBucket);
        let kept = desired.map_or_default(|grant| [Some(grant.key.id), grant.former]);
        let held = self.user.iter().flat_map(|user| user.keys.keys());
        let retired = held.filter(|id| !kept.contains(&Some(id.as_str()))).map(|id| TenantChange::DeleteAccessKey(id.clone())).collect::<Vec<_>>();
        let user = self.user.as_ref();
        Ok(match desired {
            None => iter::chain(retired, user.map(|_| TenantChange::DeleteUser)).chain(settings).collect(),
            Some(Grant { key, spec, is_read, .. }) => {
                let policy = bucket_policy(bucket, spec.append_only);
                let made = (self.bucket.is_none() && !is_read).then_some(TenantChange::CreateBucket);
                let joined = user.is_none().then_some(TenantChange::CreateUser);
                let allowed = (user.and_then(|user| user.policy.as_ref()) != Some(&policy)).then_some(TenantChange::PutUserPolicy(policy));
                let issued = match user.and_then(|user| user.keys.get(key.id)) {
                    None => Some(TenantChange::CreateAccessKey(key)),
                    Some(StatusType::Active) => None,
                    Some(_) => Some(TenantChange::ActivateAccessKey(key.id)),
                };
                let confirmed = (issued.is_some() || !retired.is_empty()).then_some(TenantChange::ConfirmAccess(key));
                let login = [made, joined, allowed, issued].into_iter().flatten();
                iter::chain(login, settings).chain(confirmed).chain(retired).collect()
            }
        })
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

// --- [OBSERVATION]

impl Server {
    pub async fn observe<'name>(&self, tenancies: impl IntoIterator<Item = Tenancy<'name>>, concurrency: NonZero<usize>) -> BTreeMap<Tenancy<'name>, Result<Tenant, ProviderError>> {
        stream::iter(tenancies)
            .map(async |tenancy| {
                let Tenancy { user, bucket } = tenancy;
                let (found, identity) = future::join(self.storage.bucket(bucket), self.identity(user)).await;
                let tenant = found.and_then(|found| Ok(Tenant { bucket: found.map(|found| found.observed), user: identity? }));
                (tenancy, tenant.map_err(ProviderError::unread(format_args!("bucket {bucket} with user {user}"))))
            })
            .buffer_unordered(concurrency.get())
            .collect()
            .await
    }

    async fn identity(&self, name: &str) -> Result<Option<Identity>, ProviderError> {
        let found = async { self.storage.setting(self.iam.get_user().user_name(name).send().await, "NoSuchEntity", "find the user") };
        let (found, keys, policy) = future::join3(found, self.access_keys(name), self.user_policy(name)).await;
        found?.map(|_| Ok(Identity { keys: keys?, policy: policy? })).transpose()
    }

    async fn access_keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, ProviderError> {
        let incomplete = || ProviderError::incomplete(PROVIDER, format_args!("an access key of {name}"));
        let listed = self.iam.list_access_keys().user_name(name).into_paginator().items().send().try_collect().await.map_err(self.storage.read_error("list the user's access keys"))?;
        listed.into_iter().map(|metadata| Ok((metadata.access_key_id.ok_or_else(incomplete)?, metadata.status.ok_or_else(incomplete)?))).collect()
    }

    async fn user_policy(&self, name: &str) -> Result<Option<Value>, ProviderError> {
        const READ: &str = "read the user's policy";
        let held = self.storage.setting(self.iam.get_user_policy().user_name(name).policy_name(name).send().await, "NoSuchEntity", READ)?;
        held.map(|held| parse(held.policy_document.as_bytes())).transpose().map_err(ProviderError::sdk(PROVIDER, READ))
    }
}

// --- [EXECUTION]

impl Server {
    pub async fn apply<'change>(
        &self,
        changes: &'change BTreeMap<Tenancy<'change>, Vec<TenantChange<'change>>>,
        concurrency: NonZero<usize>,
    ) -> BTreeMap<Tenancy<'change>, (&'change TenantChange<'change>, ProviderError)> {
        stream::iter(changes)
            .map(async |(&tenancy, planned)| {
                let applied = stream::iter(planned.iter().map(Ok)).try_for_each(async |change| self.change(tenancy, change).await.map_err(|error| (change, error)));
                applied.await.err().map(|stopped| (tenancy, stopped))
            })
            .buffer_unordered(concurrency.get())
            .filter_map(ready)
            .collect()
            .await
    }

    async fn change(&self, Tenancy { user, bucket }: Tenancy<'_>, change: &TenantChange<'_>) -> Result<(), ProviderError> {
        let (storage, iam) = (&self.storage, &self.iam);
        match change {
            TenantChange::CreateBucket => {
                let request = storage.s3.create_bucket().bucket(bucket).customize().config_override(Builder::new().retry_classifier(ThrottledAlone));
                request.send().await.map(drop).map_err(storage.write_error("create the bucket"))
            }
            TenantChange::ChangeBucket(change) => storage.change_bucket(bucket, change).await,
            TenantChange::CreateUser => {
                let request = iam.create_user().user_name(user).customize().config_override(aws_sdk_iam::config::Builder::new().retry_classifier(ThrottledAlone));
                request.send().await.map(drop).map_err(storage.write_error("create the user"))
            }
            TenantChange::PutUserPolicy(policy) => {
                let request = iam.put_user_policy().user_name(user).policy_name(user).policy_document(policy.to_string());
                request.send().await.map(drop).map_err(storage.write_error("write the user's policy"))
            }
            TenantChange::CreateAccessKey(AccessKey { id, secret, .. }) => {
                let stated = [("AccessKeyId", (*id).to_owned()), ("SecretAccessKey", (*secret).to_owned())];
                let once = aws_sdk_iam::config::Builder::new().retry_classifier(ThrottledAlone);
                let request = iam.create_access_key().user_name(user).customize().config_override(once).mutate_request(move |request| {
                    let form = request.body().bytes().map_or_default(String::from_utf8_lossy).into_owned();
                    let form = Serializer::new(form).extend_pairs(&stated).finish();
                    request.headers_mut().insert("content-length", form.len().to_string());
                    *request.body_mut() = form.into();
                });
                request.send().await.map(drop).map_err(storage.write_error("create the access key"))
            }
            TenantChange::ActivateAccessKey(id) => {
                let request = iam.update_access_key().user_name(user).access_key_id(*id).status(StatusType::Active);
                request.send().await.map(drop).map_err(storage.write_error("activate the access key"))
            }
            TenantChange::ConfirmAccess(key) => {
                let login = Builder::new().credentials_provider(key.credentials()).retry_classifier(KeyNotLoaded);
                let listed = storage.s3.list_objects_v2().bucket(bucket).max_keys(1).customize().config_override(login).send().await;
                listed.map(drop).map_err(storage.read_error("list the bucket with the access key"))
            }
            TenantChange::DeleteAccessKey(id) => iam.delete_access_key().user_name(user).access_key_id(id).send().await.map(drop).map_err(storage.write_error("delete the access key")),
            TenantChange::DeleteUser => match iam.delete_user().user_name(user).send().await {
                Err(error) if has_code(&error, "NoSuchEntity") => Ok(()),
                answer => answer.map(drop).map_err(storage.write_error("delete the user")),
            },
        }
    }
}
