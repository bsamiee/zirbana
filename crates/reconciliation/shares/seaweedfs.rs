use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{Credentials, IdentityCache, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider, SharedHttpClient};
use aws_sdk_s3::types::{BucketLifecycleConfiguration, TransitionDefaultMinimumObjectSize};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::form_urlencoded;
use validated::Validated;
use zirbana_document::measure::Days;

use crate::error::{Call, ShareFailure};

pub mod buckets;

use buckets::Configuration;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BucketPolicy {
    pub public: bool,
    pub expire: Option<Days>,
    pub lock: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub bucket: Option<Configuration>,
    pub user: Option<Identity>,
}

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, strum::IntoStaticStr)]
pub enum Action {
    CreateBucket { bucket: String },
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

impl Action {
    fn subject(&self) -> &str {
        match self {
            Self::CreateBucket { bucket }
            | Self::PutBucketPolicy { bucket, .. }
            | Self::DeleteBucketPolicy { bucket }
            | Self::PutBucketLifecycleConfiguration { bucket, .. }
            | Self::DeleteBucketLifecycle { bucket } => bucket,
            Self::CreateUser { user } | Self::CreateAccessKey { user } | Self::UpdateAccessKey { user, .. } | Self::PutUserPolicy { user, .. } | Self::ConfirmAccess { user } => user,
        }
    }
}

#[derive(Debug)]
pub struct Application<'plan> {
    pub completed: Vec<(&'plan Action, Option<String>)>,
    pub failed: Option<(&'plan Action, NEVec<ShareFailure>)>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Server {
    s3: aws_sdk_s3::Client,
    iam: aws_sdk_iam::Client,
}

impl Server {
    #[must_use]
    pub const fn new(s3: aws_sdk_s3::Client, iam: aws_sdk_iam::Client) -> Self { Self { s3, iam } }

    #[must_use]
    pub fn connect(endpoint: &str, region: &str, key: &SecretString, secret: &SecretString, timeout: Duration) -> Self {
        static HTTP: OnceLock<SharedHttpClient> = OnceLock::new();
        let http = HTTP.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https());
        let shared = SdkConfig::builder()
            .http_client(http.clone())
            .region(Region::new(region.to_owned()))
            .endpoint_url(endpoint.to_owned())
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(key.expose_secret(), secret.expose_secret(), None, None, env!("CARGO_PKG_NAME"))))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .timeout_config(TimeoutConfig::builder().operation_timeout(timeout).build())
            .build();
        Self::new(aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()), aws_sdk_iam::Client::new(&shared))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn policy(bucket: &str, lock: bool) -> Value {
    let actions: &[&str] =
        if lock { &["s3:GetObject", "s3:PutObject", "s3:ListBucket"] } else { &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"] };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

pub fn plan(user: &str, desired: Option<(&str, BucketPolicy)>, seen: &Objects) -> Result<Vec<Action>, NEVec<ShareFailure>> {
    let retire = |kept| {
        seen.user.iter().flat_map(|identity| &identity.keys).filter(move |&(key, status)| *status == StatusType::Active && Some(key.as_str()) != kept).map(move |(key, _)| Action::UpdateAccessKey {
            user: user.to_owned(),
            key: key.clone(),
            status: StatusType::Inactive,
        })
    };
    let configuration = seen.bucket.as_ref().unwrap_or(&Configuration::default()).changes(user, desired.map(|(_, policy)| policy)).ok()?;
    let Some((key, choice)) = desired else { return Ok(retire(None).chain(configuration).collect()) };
    let identity = seen.user.as_ref();
    let stated = policy(user, choice.lock);
    let bucket = seen.bucket.is_none().then(|| Action::CreateBucket { bucket: user.to_owned() });
    let created = identity.is_none().then(|| Action::CreateUser { user: user.to_owned() });
    let keyed = match identity.and_then(|held| held.keys.get(key)) {
        None => Some(Action::CreateAccessKey { user: user.to_owned() }),
        Some(StatusType::Active) => None,
        Some(_) => Some(Action::UpdateAccessKey { user: user.to_owned(), key: key.to_owned(), status: StatusType::Active }),
    };
    let policed = identity.is_none_or(|held| held.policy.as_ref() != Some(&stated)).then(|| Action::PutUserPolicy { user: user.to_owned(), policy: stated });
    let mut others = retire(Some(key)).peekable();
    let confirm = others.peek().map(|_| Action::ConfirmAccess { user: user.to_owned() });
    Ok(iter::chain(bucket, configuration).chain(created).chain(keyed).chain(policed).chain(confirm).chain(others).collect())
}

impl Server {
    pub async fn observe<'shares>(&self, shares: impl IntoIterator<Item = &'shares str>, bound: NonZero<usize>) -> BTreeMap<&'shares str, Result<Objects, NEVec<ShareFailure>>> {
        fn found<T>(action: &'static str, share: &str, answer: Result<T, aws_sdk_iam::Error>) -> Result<Option<T>, ShareFailure> {
            match answer {
                Ok(output) => Ok(Some(output)),
                Err(aws_sdk_iam::Error::NoSuchEntityException(_)) => Ok(None),
                Err(source) => Err(ShareFailure::Iam { call: Call::Seaweedfs { action, share: share.to_owned() }, source: Box::new(source) }),
            }
        }
        let readings = stream::iter(shares).map(async |share| {
            let user = async {
                let existing = self.iam.get_user().user_name(share).send().await.map_err(aws_sdk_iam::Error::from);
                let details = found("GetUser", share, existing)?.map(|_| {
                    let listed = self.iam.list_access_keys().user_name(share).into_paginator().items().send().try_collect();
                    let policed = self.iam.get_user_policy().user_name(share).policy_name(share).send();
                    future::join(listed, policed)
                });
                Ok::<_, ShareFailure>(future::OptionFuture::from(details).await)
            };
            let (bucket, user) = future::join(Configuration::read(&self.s3, share), user).await;
            (share, bucket, user)
        });
        let observed = readings.buffer_unordered(bound.get()).map(|(share, bucket, user)| {
            let incomplete = |field| move || ShareFailure::Incomplete { call: Call::Seaweedfs { action: "ListAccessKeys", share: share.to_owned() }, field };
            let user = match user {
                Err(failure) => Validated::Fail(NEVec::new(failure)),
                Ok(None) => Validated::Good(None),
                Ok(Some((listed, policed))) => {
                    let keys = listed.map_err(|source| ShareFailure::Iam { call: Call::Seaweedfs { action: "ListAccessKeys", share: share.to_owned() }, source: Box::new(source.into()) }).and_then(
                        |entries: Vec<_>| {
                            entries.into_iter().map(|metadata| Ok((metadata.access_key_id.ok_or_else(incomplete("AccessKeyId"))?, metadata.status.ok_or_else(incomplete("Status"))?))).collect::<Result<
                                BTreeMap<_, _>,
                                ShareFailure,
                            >>(
                            )
                        },
                    );
                    let undecoded = |source| ShareFailure::Undecoded { call: Call::Seaweedfs { action: "GetUserPolicy", share: share.to_owned() }, source };
                    let policy = found("GetUserPolicy", share, policed.map_err(aws_sdk_iam::Error::from))
                        .transpose()
                        .map(|output| {
                            let document = output?.policy_document;
                            let trimmed = document.trim_start();
                            let decoded = (!trimmed.starts_with('{') && !trimmed.contains(['&', '=']))
                                .then(|| form_urlencoded::parse(trimmed.as_bytes()).next().map(|(body, _)| body.into_owned()))
                                .flatten();
                            zirbana_document::wire::read(decoded.as_deref().unwrap_or(&document).as_bytes()).map_err(undecoded)
                        })
                        .transpose();
                    Validated::from(keys).map2(Validated::from(policy), |statuses, policy| Some(Identity { keys: statuses, policy }))
                }
            };
            (share, bucket.map2(user, |bucket, user| Objects { bucket, user }).ok())
        });
        observed.collect().await
    }

    pub async fn apply<'plan, 'credentials>(
        &self,
        steps: &'plan [Action],
        key: impl Fn(&str) -> Result<(&'credentials SecretString, &'credentials SecretString), NEVec<ShareFailure>>,
        bound: NonZero<usize>,
    ) -> BTreeMap<&'plan str, Application<'plan>> {
        let grouped = zirbana_document::error::grouped(steps.iter().map(|step| (step.subject(), [step])));
        stream::iter(grouped)
            .map(async |(owner, group): (&str, Vec<&Action>)| {
                let mut completed = Vec::with_capacity(group.len());
                for step in group {
                    let performed = async {
                        let action = <&'static str>::from(step);
                        let iam = |source: aws_sdk_iam::Error| ShareFailure::Iam { call: Call::Seaweedfs { action, share: step.subject().to_owned() }, source: Box::new(source) };
                        let s3 = buckets::failed(step.subject(), action);
                        match step {
                            Action::CreateBucket { bucket } => self
                                .s3
                                .create_bucket()
                                .bucket(bucket)
                                .customize()
                                .config_override(aws_sdk_s3::config::Builder::new().retry_config(RetryConfig::disabled()))
                                .send()
                                .await
                                .map(|output| acknowledged(&output))
                                .map_err(Into::into)
                                .map_err(s3),
                            Action::PutBucketPolicy { bucket, policy } =>
                                self.s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send().await.map(|output| acknowledged(&output)).map_err(Into::into).map_err(s3),
                            Action::DeleteBucketPolicy { bucket } => self.s3.delete_bucket_policy().bucket(bucket).send().await.map(|output| acknowledged(&output)).map_err(Into::into).map_err(s3),
                            Action::PutBucketLifecycleConfiguration { bucket, lifecycle, minimum } => self
                                .s3
                                .put_bucket_lifecycle_configuration()
                                .bucket(bucket)
                                .lifecycle_configuration(lifecycle.clone())
                                .set_transition_default_minimum_object_size(minimum.clone())
                                .send()
                                .await
                                .map(|output| acknowledged(&output))
                                .map_err(Into::into)
                                .map_err(s3),
                            Action::DeleteBucketLifecycle { bucket } =>
                                self.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(|output| acknowledged(&output)).map_err(Into::into).map_err(s3),
                            Action::CreateUser { user } => self
                                .iam
                                .create_user()
                                .user_name(user)
                                .customize()
                                .config_override(aws_sdk_iam::config::Builder::new().retry_config(RetryConfig::disabled()))
                                .send()
                                .await
                                .map(|output| acknowledged(&output))
                                .map_err(Into::into)
                                .map_err(iam),
                            Action::CreateAccessKey { user } => {
                                let (id, secret) = key(user)?;
                                let suffix =
                                    form_urlencoded::Serializer::new(String::new()).append_pair("AccessKeyId", id.expose_secret()).append_pair("SecretAccessKey", secret.expose_secret()).finish();
                                self.iam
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
                                    .map_err(Into::into)
                                    .map_err(iam)
                                    .and_then(|answer| {
                                        answer
                                            .access_key()
                                            .filter(|issued| {
                                                issued.user_name() == user
                                                    && issued.access_key_id() == id.expose_secret()
                                                    && issued.secret_access_key() == secret.expose_secret()
                                                    && issued.status() == &StatusType::Active
                                            })
                                            .map(|_| answer.request_id().map(str::to_owned))
                                            .ok_or_else(|| ShareFailure::Incomplete { call: Call::Seaweedfs { action, share: user.clone() }, field: "caller-specified active access key" })
                                    })
                            }
                            Action::UpdateAccessKey { user, key: held, status } => self
                                .iam
                                .update_access_key()
                                .user_name(user)
                                .access_key_id(held)
                                .status(status.clone())
                                .send()
                                .await
                                .map(|output| acknowledged(&output))
                                .map_err(Into::into)
                                .map_err(iam),
                            Action::ConfirmAccess { user } => {
                                let (id, secret) = key(user)?;
                                let credentials = Credentials::new(id.expose_secret(), secret.expose_secret(), None, None, env!("CARGO_PKG_NAME"));
                                let config = self.s3.config().to_builder().credentials_provider(credentials).identity_cache(IdentityCache::no_cache()).build();
                                aws_sdk_s3::Client::from_conf(config).list_objects_v2().bucket(user).max_keys(1).send().await.map(|output| acknowledged(&output)).map_err(Into::into).map_err(s3)
                            }
                            Action::PutUserPolicy { user, policy } => self
                                .iam
                                .put_user_policy()
                                .user_name(user)
                                .policy_name(user)
                                .policy_document(policy.to_string())
                                .send()
                                .await
                                .map(|output| acknowledged(&output))
                                .map_err(Into::into)
                                .map_err(iam),
                        }
                        .map_err(NEVec::new)
                    };
                    match performed.await {
                        Ok(id) => completed.push((step, id)),
                        Err(error) => return (owner, Application { completed, failed: Some((step, error)) }),
                    }
                }
                (owner, Application { completed, failed: None })
            })
            .buffer_unordered(bound.get())
            .collect()
            .await
    }
}

fn acknowledged(output: &impl RequestId) -> Option<String> { output.request_id().map(str::to_owned) }
