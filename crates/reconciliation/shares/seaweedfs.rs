use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::types::{BucketLifecycleConfiguration, TransitionDefaultMinimumObjectSize};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use futures::{StreamExt, future, stream};
use itertools::{EitherOrBoth, Itertools};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::form_urlencoded;
use validated::Validated;
use zirbana_document::seaweedfs::REGION;
use zirbana_document::{Generated, Member, ports};
use zirbana_plan::BucketPolicy;

use crate::{Call, Instance, SharesError, Wanted};

mod buckets;

pub use buckets::Configuration;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Kept<'kept> {
    pub spelling: &'kept str,
    pub key: &'kept str,
    pub policy: BucketPolicy,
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
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Server {
    s3: aws_sdk_s3::Client,
    iam: aws_sdk_iam::Client,
}

impl Server {
    fn reached(instance: &Instance<'_>) -> Validated<Self, SharesError> {
        const PORT: NonZero<u16> = {
            let [port] = *ports(Member::Seaweedfs).as_array().unwrap();
            port
        };
        let word = |generated| Validated::from(instance.secret(generated));
        Validated::from(instance.port(PORT)).map3(word(Generated::AccessKeyId), word(Generated::SecretAccessKey), |port, key, secret| {
            let shared = SdkConfig::builder()
                .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
                .region(Region::from_static(REGION))
                .endpoint_url(format!("http://{}", SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()))))
                .credentials_provider(SharedCredentialsProvider::new(Credentials::new(key.expose_secret(), secret.expose_secret(), None, None, env!("CARGO_PKG_NAME"))))
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
                .retry_config(RetryConfig::disabled())
                .build();
            Self { s3: aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()), iam: aws_sdk_iam::Client::new(&shared) }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn policy(bucket: &str, lock: bool) -> Value {
    let actions: &[&str] =
        if lock { &["s3:GetObject", "s3:PutObject", "s3:ListBucket"] } else { &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"] };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

pub fn actions(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Result<Vec<Action>, NEVec<SharesError>> {
    let retired = |user: &str, identity: &Identity, kept: Option<&str>| {
        let active = identity.keys.iter().filter(move |&(key, status)| *status == StatusType::Active && Some(key.as_str()) != kept);
        active.map(move |(key, _)| Action::UpdateAccessKey { user: user.to_owned(), key: key.clone(), status: StatusType::Inactive }).collect::<Vec<_>>()
    };
    let made = |user: &str, key: &str, choice: BucketPolicy, seen: &Objects| {
        let (identity, stated) = (seen.user.as_ref(), policy(user, choice.lock));
        let bucket = seen.bucket.is_none().then(|| Action::CreateBucket { bucket: user.to_owned() });
        let configuration = seen.bucket.as_ref().unwrap_or(&Configuration::default()).actions(user, choice);
        let putting = Action::PutUserPolicy { user: user.to_owned(), policy: stated.clone() };
        let created = identity.is_none().then(|| [Action::CreateUser { user: user.to_owned() }, Action::CreateAccessKey { user: user.to_owned() }, putting.clone()]);
        let keyed = match identity.map(move |held| held.keys.get(key)) {
            Some(None) => Some(Action::CreateAccessKey { user: user.to_owned() }),
            Some(Some(status)) if *status != StatusType::Active => Some(Action::UpdateAccessKey { user: user.to_owned(), key: key.to_owned(), status: StatusType::Active }),
            Some(Some(_)) | None => None,
        };
        let policed = identity.filter(|held| held.policy.as_ref() != Some(&stated)).map(|_| putting);
        let others = identity.into_iter().flat_map(move |held| retired(user, held, Some(key)));
        configuration.map(|configured| iter::chain(bucket, configured).chain(created.into_iter().flatten()).chain(keyed).chain(policed).chain(others).collect::<Vec<_>>())
    };
    let asked = wanted.iter().map(|share| (share.spelling, (share.key, share.policy))).collect::<BTreeMap<_, _>>();
    let nothing = Objects::default();
    let joined = asked.into_iter().merge_join_by(observed, |&(spelling, _), &(held, _)| spelling.cmp(held.as_str()));
    let changes = joined.map(|pair| match pair {
        EitherOrBoth::Left((spelling, (key, policy))) => made(spelling, key, policy, &nothing),
        EitherOrBoth::Both((spelling, (key, policy)), (_, seen)) => made(spelling, key, policy, seen),
        EitherOrBoth::Right((spelling, seen)) => {
            let configuration = seen.bucket.as_ref().map_or_else(|| Validated::Good(Vec::new()), |read| read.retired(spelling));
            configuration.map(|configured| seen.user.iter().flat_map(|held| retired(spelling, held, None)).chain(configured).collect())
        }
    });
    changes.collect::<Validated<Vec<_>, _>>().ok().map(|steps| steps.into_iter().flatten().collect())
}

pub async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Action>, NEVec<SharesError>> {
    fn found<T>(action: &'static str, share: &str, answer: Result<T, aws_sdk_iam::Error>) -> Result<Option<T>, SharesError> {
        match answer {
            Ok(output) => Ok(Some(output)),
            Err(aws_sdk_iam::Error::NoSuchEntityException(_)) => Ok(None),
            Err(source) => Err(SharesError::Iam { call: Call::Seaweedfs { action, share: share.to_owned() }, source: Box::new(source) }),
        }
    }
    let requested_keys = wanted.iter().map(|share| {
        let policy = share.bucket.ok_or_else(|| SharesError::Incomplete { call: Call::Seaweedfs { action: "reconciliation", share: share.spelling.to_owned() }, field: "bucket policy" })?;
        instance.kept(share.spelling, Generated::AccessKeyId).map(|key| Kept { spelling: share.spelling, key: key.expose_secret(), policy })
    });
    let (server, kept) = Server::reached(instance).map2(requested_keys.collect::<Validated<Vec<_>, _>>(), |server, kept| (server, kept)).ok()?;
    let readings = stream::iter(instance.spellings(wanted)).map(async |share| {
        let user = async {
            let existing = server.iam.get_user().user_name(share).send().await.map_err(aws_sdk_iam::Error::from);
            let details = found("GetUser", share, existing)?.map(|_| {
                let listed = server.iam.list_access_keys().user_name(share).into_paginator().items().send().try_collect();
                let policed = server.iam.get_user_policy().user_name(share).policy_name(share).send();
                future::join(listed, policed)
            });
            Ok::<_, SharesError>(future::OptionFuture::from(details).await)
        };
        let (bucket, user) = future::join(Configuration::read(&server.s3, share), user).await;
        (share, bucket, user)
    });
    let observed = readings.buffer_unordered(bound.get()).map(|(share, bucket, user)| {
        let incomplete = |field| move || SharesError::Incomplete { call: Call::Seaweedfs { action: "ListAccessKeys", share: share.to_owned() }, field };
        let user = match user {
            Err(failure) => Validated::Fail(NEVec::new(failure)),
            Ok(None) => Validated::Good(None),
            Ok(Some((listed, policed))) => {
                let listing = found("ListAccessKeys", share, listed.map_err(aws_sdk_iam::Error::from));
                let keys = listing
                    .transpose()
                    .into_iter()
                    .flatten_ok()
                    .map(|entry| {
                        let metadata = entry?;
                        Ok((metadata.access_key_id.ok_or_else(incomplete("AccessKeyId"))?, metadata.status.ok_or_else(incomplete("Status"))?))
                    })
                    .collect::<Result<BTreeMap<_, _>, SharesError>>();
                let undecoded = |source| SharesError::Undecoded { call: Call::Seaweedfs { action: "GetUserPolicy", share: share.to_owned() }, source };
                let policy = found("GetUserPolicy", share, policed.map_err(aws_sdk_iam::Error::from))
                    .transpose()
                    .map(|output| zirbana_document::read(output?.policy_document.as_bytes()).map_err(undecoded))
                    .transpose();
                Validated::from(keys).map2(Validated::from(policy), |statuses, policy| Some(Identity { keys: statuses, policy }))
            }
        };
        bucket.map2(user, |bucket, user| (share.to_owned(), Objects { bucket, user }))
    });
    actions(&kept, &observed.collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?)
}

pub async fn carried(instance: &Instance<'_>, steps: &[Action]) -> Result<(), NEVec<SharesError>> {
    fn share(step: &Action) -> &str {
        match step {
            Action::CreateBucket { bucket }
            | Action::PutBucketPolicy { bucket, .. }
            | Action::DeleteBucketPolicy { bucket }
            | Action::PutBucketLifecycleConfiguration { bucket, .. }
            | Action::DeleteBucketLifecycle { bucket } => bucket,
            Action::CreateUser { user } | Action::CreateAccessKey { user } | Action::UpdateAccessKey { user, .. } | Action::PutUserPolicy { user, .. } => user,
        }
    }
    let keyed = steps.iter().filter_map(|step| match step {
        Action::CreateAccessKey { user } => Some(key(instance, user).map(drop)),
        _ => None,
    });
    let server = Server::reached(instance).map2(keyed.collect::<Validated<Vec<()>, _>>(), |server, _| server).ok()?;
    let outcomes = stream::iter(steps.chunk_by(|left, right| share(left) == share(right)))
        .then(async |group| {
            for step in group {
                let action = <&'static str>::from(step);
                let iam = |source: aws_sdk_iam::Error| SharesError::Iam { call: Call::Seaweedfs { action, share: share(step).to_owned() }, source: Box::new(source) };
                let s3 = buckets::failed(share(step), action);
                match step {
                    Action::CreateBucket { bucket } => server.s3.create_bucket().bucket(bucket).send().await.map(drop).map_err(Into::into).map_err(s3),
                    Action::PutBucketPolicy { bucket, policy } => server.s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send().await.map(drop).map_err(Into::into).map_err(s3),
                    Action::DeleteBucketPolicy { bucket } => server.s3.delete_bucket_policy().bucket(bucket).send().await.map(drop).map_err(Into::into).map_err(s3),
                    Action::PutBucketLifecycleConfiguration { bucket, lifecycle, minimum } => server
                        .s3
                        .put_bucket_lifecycle_configuration()
                        .bucket(bucket)
                        .lifecycle_configuration(lifecycle.clone())
                        .set_transition_default_minimum_object_size(minimum.clone())
                        .send()
                        .await
                        .map(drop)
                        .map_err(Into::into)
                        .map_err(s3),
                    Action::DeleteBucketLifecycle { bucket } => server.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(drop).map_err(Into::into).map_err(s3),
                    Action::CreateUser { user } => server.iam.create_user().user_name(user).send().await.map(drop).map_err(Into::into).map_err(iam),
                    Action::CreateAccessKey { user } => {
                        let (id, secret) = key(instance, user).ok()?;
                        let suffix = form_urlencoded::Serializer::new(String::new()).append_pair("AccessKeyId", id.expose_secret()).append_pair("SecretAccessKey", secret.expose_secret()).finish();
                        server
                            .iam
                            .create_access_key()
                            .user_name(user)
                            .customize()
                            .mutate_request(move |request| {
                                let written = [request.body().bytes().unwrap_or_default(), b"&", suffix.as_bytes()].concat();
                                request.headers_mut().insert("content-length", written.len().to_string());
                                *request.body_mut() = written.into();
                            })
                            .send()
                            .await
                            .map_err(Into::into)
                            .map_err(iam)
                            .and_then(|answer| {
                                answer
                                    .access_key()
                                    .filter(|issued| issued.access_key_id() == id.expose_secret() && issued.status() == &StatusType::Active)
                                    .map(drop)
                                    .ok_or_else(|| SharesError::Incomplete { call: Call::Seaweedfs { action, share: user.clone() }, field: "caller-specified active access key" })
                            })
                    }
                    Action::UpdateAccessKey { user, key: held, status } =>
                        server.iam.update_access_key().user_name(user).access_key_id(held).status(status.clone()).send().await.map(drop).map_err(Into::into).map_err(iam),
                    Action::PutUserPolicy { user, policy } =>
                        server.iam.put_user_policy().user_name(user).policy_name(user).policy_document(policy.to_string()).send().await.map(drop).map_err(Into::into).map_err(iam),
                }?;
            }
            Ok(())
        })
        .collect::<Vec<Result<(), NEVec<SharesError>>>>()
        .await;
    outcomes.into_iter().map(|outcome| outcome.map_or_else(Validated::Fail, Validated::Good)).collect::<Validated<(), _>>().ok()
}

fn key<'record>(instance: &Instance<'record>, user: &str) -> Validated<(&'record SecretString, &'record SecretString), SharesError> {
    let kept = |word| Validated::from(instance.kept(user, word));
    kept(Generated::AccessKeyId).map2(kept(Generated::SecretAccessKey), |id, secret| (id, secret))
}
