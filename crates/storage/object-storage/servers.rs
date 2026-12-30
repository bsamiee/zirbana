use core::{convert::identity, fmt::Debug, future::ready, iter, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::{Client, config::Builder, config::timeout::TimeoutConfig, error::ProvideErrorMetadata};
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_types::SdkConfig;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use http::StatusCode;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana_accounts::{Deadline, Difference, Pending, Provider, ProviderError, Refusal, aws_sdk::AccessKey, present};

use self::{rustfs::Rustfs, seaweedfs::Seaweedfs};
use crate::buckets::{Bucket, BucketChange, BucketSpec, Reading, RetentionState, Versions};
use crate::capabilities::{Capabilities, Enforcement, ObjectProperty};
use crate::endpoint::Endpoint;
use crate::s3::ObjectStorage;

// --- [MODULES] -------------------------------------------------------------------------

mod rustfs;
mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

pub const CREATE_ONLY: (&str, &str) = ("If-None-Match", "*");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Seaweedfs,
    Rustfs,
}

impl Engine {
    pub const CAPABILITIES: Capabilities = Capabilities {
        conditional_writes: Enforcement::Supported,
        conditional_deletes: Enforcement::Supported,
        batched_deletes: true,
        checksums: true,
        missing_properties: &[ObjectProperty::EventHold],
        ..
    };
}

impl From<Engine> for Provider {
    fn from(engine: Engine) -> Self {
        match engine {
            Engine::Seaweedfs => Self::Seaweedfs,
            Engine::Rustfs => Self::Rustfs,
        }
    }
}

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Management {
    Create(BucketSpec),
    Adopt(BucketSpec),
    Relinquish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access<'request> {
    Read,
    Append,
    Write,
    Policy(&'request Value),
}

impl Access<'_> {
    const fn within(self, lock: Option<bool>) -> Result<Self, Refusal> {
        match (self, lock) {
            (Self::Write, None) => Err(Refusal::State("its settings were not read, and a lock among them limits who may write")),
            (Self::Write, Some(true)) => Ok(Self::Append),
            (Self::Write, Some(false)) | (Self::Read | Self::Append | Self::Policy(_), _) => Ok(self),
        }
    }

    fn policy(self, engine: Engine, bucket: &str) -> Value {
        const READ: &[&str] = &["s3:GetObject", "s3:ListBucket"];
        const PUT: &[&str] = &["s3:PutObject"];
        const UNFINISHED_UPLOADS: &[&str] = &["s3:AbortMultipartUpload", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts"];
        const CHANGE: &[&str] = &["s3:DeleteObject", "s3:GetObjectTagging", "s3:PutObjectTagging"];
        let resource = format!("arn:aws:s3:::{bucket}");
        let resources = json!([resource, format!("{resource}/*")]);
        let allow = |actions: &[&[&str]], condition: Option<Value>| {
            let grant = [("Effect", json!("Allow")), ("Action", json!(actions.concat())), ("Resource", resources.clone())];
            Value::from_iter(grant.into_iter().chain(condition.map(|condition| ("Condition", condition))))
        };
        let statements = match (self, engine) {
            (Self::Policy(policy), _) => return policy.clone(),
            (Self::Read, _) => vec![allow(&[READ], None)],
            (Self::Write, _) => vec![allow(&[READ, PUT, UNFINISHED_UPLOADS, CHANGE], None)],
            (Self::Append, Engine::Seaweedfs) => vec![allow(&[READ, PUT, UNFINISHED_UPLOADS], None)],
            (Self::Append, Engine::Rustfs) => vec![
                allow(&[READ, UNFINISHED_UPLOADS], None),
                allow(&[PUT], Some(json!({ "StringEquals": { "s3:if-none-match": CREATE_ONLY.1 } }))),
                allow(&[PUT], Some(json!({ "Bool": { "s3:ObjectCreationOperation": "false" } }))),
            ],
        };
        json!({ "Version": "2012-10-17", "Statement": statements })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Grant<'request> {
    pub bucket: &'request str,
    pub access: Access<'request> = Access::Write,
    pub key: AccessKey<'request>,
    pub former: Option<&'request str> = None,
}

impl Grant<'_> {
    fn authorized(self, engine: Engine, bucket: Option<&Result<BucketPlan, ProviderError>>) -> Result<(Self, Value), ProviderError> {
        let access = match bucket {
            Some(Ok(plan)) if plan.creates || plan.observed.is_some() => self.access.within(plan.lock),
            Some(Err(_)) => self.access.within(None),
            Some(Ok(_)) | None => Err(Refusal::Absent),
        };
        let access = access.map_err(|refusal| Provider::from(engine).refuse(self.bucket, refusal))?;
        Ok((self, access.policy(engine, self.bucket)))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Desired<'request> {
    pub buckets: BTreeMap<&'request str, Management>,
    pub users: BTreeMap<&'request str, Option<Grant<'request>>>,
}

impl<'request> Desired<'request> {
    fn plan(&self, engine: Engine, Observation { buckets, users }: Observation<'request>) -> Plan<'request> {
        let buckets = buckets.into_iter().map(|(name, observed)| (name, observed.map(|observed| BucketPlan::new(engine, name, self.buckets.get(name), observed))));
        let buckets = buckets.collect::<BTreeMap<_, _>>();
        let users = users.into_iter().map(|(name, observed)| {
            let planned = observed.and_then(|observed| {
                let desired = self.users.get(name).copied().flatten().map(|grant| grant.authorized(engine, buckets.get(grant.bucket)));
                Ok(UserPlan::new(observed, desired.transpose()?))
            });
            (name, planned)
        });
        let users = users.collect();
        Plan { buckets, users }
    }
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct User {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

struct Observation<'request> {
    buckets: BTreeMap<&'request str, Result<Option<Bucket>, ProviderError>>,
    users: BTreeMap<&'request str, Result<Option<User>, ProviderError>>,
}

// --- [PLANS]

#[derive(Debug)]
pub struct BucketPlan {
    pub observed: Option<Bucket>,
    pub differences: Result<Vec<Difference>, NEVec<ProviderError>>,
    pub deletes_objects: bool,
    lock: Option<bool>,
    creates: bool,
    changes: Vec<BucketChange>,
}

impl BucketPlan {
    fn new(engine: Engine, name: &str, management: Option<&Management>, observed: Option<Bucket>) -> Self {
        let (provider, absent) = (Provider::from(engine), Bucket { .. });
        let bucket = observed.as_ref().unwrap_or(&absent);
        let (spec, changes) = match (management, &observed) {
            (None, _) | (Some(Management::Relinquish), None) => (None, Ok(Vec::new())),
            (Some(Management::Adopt(spec)), None) => (Some(spec), Err(NEVec::new(provider.refuse(name, Refusal::Absent)))),
            (Some(Management::Relinquish), Some(_)) => (None, bucket.changes(name, None, provider, Engine::CAPABILITIES)),
            (Some(Management::Create(spec) | Management::Adopt(spec)), _) => (Some(spec), bucket.changes(name, Some(spec), provider, Engine::CAPABILITIES)),
        };
        let lock = match (spec, &bucket.retention) {
            (Some(spec), _) => Some(spec.versions == Versions::Locked),
            (None, Reading::Known(retention)) => Some(*retention != RetentionState::default()),
            (None, Reading::Unsupported | Reading::Unread(_)) => None,
        };
        let (changes, refused) = changes.map_or_else(|refused| (Vec::new(), Some(refused)), |changes| (changes, None));
        let creates = observed.is_none() && refused.is_none() && matches!(management, Some(Management::Create(_)));
        let created = creates.then(|| Difference::new("bucket", true, false));
        let differences = refused.map_or_else(|| Ok(created.into_iter().chain(changes.iter().map(|change| bucket.difference(change))).collect()), Err);
        let deletes_objects = observed.is_some() && changes.iter().any(|change| change.deletes_objects(bucket));
        Self { observed, differences, deletes_objects, lock, creates, changes }
    }
}

#[derive(Debug)]
pub struct UserPlan<'request> {
    pub differences: Vec<Difference>,
    observed: Option<User>,
    desired: Option<(Grant<'request>, Value)>,
}

impl<'request> UserPlan<'request> {
    fn new(observed: Option<User>, desired: Option<(Grant<'request>, Value)>) -> Self {
        let absent = User::default();
        let User { keys, policy } = observed.as_ref().unwrap_or(&absent);
        let compared = match &desired {
            None => vec![Difference::new("user", false, observed.is_some())],
            Some((Grant { key, former, .. }, document)) => vec![
                Difference::new("user", true, observed.is_some()),
                Difference::new("policy", document, policy),
                Difference::new("accessKey", StatusType::Active.as_str(), keys.get(key.id).map(StatusType::as_str)),
                Difference::new("otherAccessKeys", 0, superseded(keys, *key, *former).count()),
            ],
        };
        let differences = compared.into_iter().filter(|difference| difference.desired != difference.observed).collect();
        Self { differences, observed, desired }
    }
}

fn superseded<'keys>(keys: &'keys BTreeMap<String, StatusType>, key: AccessKey<'_>, former: Option<&str>) -> impl Iterator<Item = &'keys str> {
    keys.keys().map(String::as_str).filter(move |id| *id != key.id && Some(*id) != former)
}

#[derive(Debug)]
pub struct Plan<'request> {
    pub buckets: BTreeMap<&'request str, Result<BucketPlan, ProviderError>>,
    pub users: BTreeMap<&'request str, Result<UserPlan<'request>, ProviderError>>,
}

impl<'request> Plan<'request> {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let is_current = |plan: &Result<BucketPlan, ProviderError>| plan.as_ref().is_ok_and(|plan| plan.differences.as_ref().is_ok_and(Vec::is_empty));
        self.buckets.values().all(is_current) && self.users.values().all(|plan| plan.as_ref().is_ok_and(|plan| plan.differences.is_empty()))
    }

    pub fn locked(&self) -> impl Iterator<Item = &'request str> { self.buckets.iter().filter(|(_, plan)| plan.as_ref().is_ok_and(|plan| plan.lock == Some(true))).map(|(name, _)| *name) }
}

#[derive(Debug, Default)]
pub struct Failures<'request> {
    pub buckets: BTreeMap<&'request str, NEVec<ProviderError>>,
    pub users: BTreeMap<&'request str, ProviderError>,
}

impl Failures<'_> {
    pub fn into_errors(self) -> impl Iterator<Item = ProviderError> { iter::chain(self.buckets.into_values().flatten(), self.users.into_values()) }
}

// --- [SERVERS]

#[async_trait]
trait Users: Debug + Send + Sync {
    async fn find(&self, name: &str) -> Result<Option<User>, ProviderError>;

    async fn keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, ProviderError>;

    async fn create(&self, name: &str) -> Result<(), ProviderError>;

    async fn put_policy(&self, name: &str, policy: &Value) -> Result<(), ProviderError>;

    async fn create_key(&self, name: &str, key: AccessKey<'_>) -> Result<(), ProviderError>;

    async fn activate_key(&self, name: &str, id: &str) -> Result<(), ProviderError>;

    async fn delete_key(&self, name: &str, id: &str) -> Result<(), ProviderError>;

    async fn delete(&self, name: &str) -> Result<(), ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Server {
    engine: Engine,
    storage: ObjectStorage,
    users: Arc<dyn Users>,
    limit: Duration,
}

impl Server {
    #[must_use]
    pub fn new(engine: Engine, config: &SdkConfig) -> Self {
        const LIMIT: Duration = Duration::from_secs(90);
        let client = Client::from_conf(Builder::from(config).force_path_style(true).build());
        let storage = ObjectStorage { provider: engine.into(), capabilities: Engine::CAPABILITIES, ..ObjectStorage::from(client) };
        let users: Arc<dyn Users> = match engine {
            Engine::Seaweedfs => Arc::new(Seaweedfs { storage: storage.clone(), client: aws_sdk_iam::Client::new(config) }),
            Engine::Rustfs => Arc::new(Rustfs(storage.clone())),
        };
        Self { engine, storage, users, limit: config.timeout_config().and_then(TimeoutConfig::operation_timeout).unwrap_or(LIMIT) }
    }

    #[must_use]
    pub fn connect(engine: Engine, endpoint: &Endpoint, administrator: AccessKey<'_>, timeout: Duration) -> Self {
        let timeout = TimeoutConfig::builder().operation_timeout(timeout).build();
        Self::new(engine, &endpoint.config(administrator).http_client(endpoint.http_client(ProxyConfig::disabled())).timeout_config(timeout).build())
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }

    pub async fn user(&self, name: &str) -> Result<Option<User>, ProviderError> { self.users.find(name).await }

    pub async fn create_bucket(&self, name: &str) -> Result<(), ProviderError> {
        match self.storage.s3.create_bucket().bucket(name).send().await {
            Err(error) if error.code() == Some("BucketAlreadyOwnedByYou") => Ok(()),
            answer => answer.map(drop).map_err(self.storage.write_error("create the bucket")),
        }
    }

    // --- [RECONCILIATION]

    pub async fn plan<'request>(&self, desired: &Desired<'request>, concurrency: NonZero<usize>) -> Result<Plan<'request>, ProviderError> {
        Ok(desired.plan(self.engine, self.observe(desired, concurrency).await?))
    }

    async fn observe<'request>(&self, desired: &Desired<'request>, concurrency: NonZero<usize>) -> Result<Observation<'request>, ProviderError> {
        let present = self.storage.bucket_names().await?;
        let buckets = desired.buckets.keys().copied().chain(desired.users.values().flatten().map(|grant| grant.bucket)).collect::<BTreeSet<_>>();
        let subjects = buckets.into_iter().map(Either::Left).chain(desired.users.keys().copied().map(Either::Right));
        let reading = stream::iter(subjects).map(async |subject| match subject {
            Either::Left(name) => {
                let bucket = OptionFuture::from(present.get(name).map(|name| self.storage.bucket(name))).await.transpose();
                Either::Left((name, bucket.map(|bucket| Some(bucket??.observed)).map_err(ProviderError::unread(format_args!("bucket {name}")))))
            }
            Either::Right(name) => Either::Right((name, self.users.find(name).await.map_err(ProviderError::unread(format_args!("user {name}"))))),
        });
        let (buckets, users) = reading.buffer_unordered(concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_map(identity);
        Ok(Observation { buckets, users })
    }

    pub async fn apply<'request>(&self, Plan { buckets, users }: Plan<'request>, concurrency: NonZero<usize>) -> Failures<'request> {
        let creating = buckets.iter().filter(|(_, plan)| plan.as_ref().is_ok_and(|plan| plan.creates)).map(|(name, _)| *name).collect::<Vec<_>>();
        let creating = stream::iter(creating).map(async |name| self.create_bucket(name).await.err().map(|error| (name, error)));
        let missing = creating.buffer_unordered(concurrency.get()).filter_map(ready).collect::<BTreeMap<_, _>>().await;
        let (users, waiting): (Vec<_>, Vec<_>) = users.into_iter().partition_map(|(name, plan)| match plan {
            Ok(UserPlan { desired: Some((Grant { bucket, .. }, _)), .. }) if missing.contains_key(bucket) => Either::Right((name, self.storage.provider.refuse(bucket, Refusal::Absent))),
            plan => Either::Left((name, plan)),
        });
        let changes = buckets.into_iter().filter(|(name, _)| !missing.contains_key(name)).map(Either::Left).chain(users.into_iter().map(Either::Right)).collect::<Vec<_>>();
        let changing = stream::iter(changes).map(async |change| match change {
            Either::Left((name, plan)) => self.change_bucket(name, plan).await.err().map(|errors| Either::Left((name, errors))),
            Either::Right((name, plan)) => {
                let changed = async { self.change_user(name, plan?).await };
                changed.await.err().map(|error| Either::Right((name, error)))
            }
        });
        let failed = changing.buffer_unordered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await;
        let (unchanged, refused): (Vec<_>, Vec<_>) = failed.into_iter().partition_map(identity);
        Failures { buckets: missing.into_iter().map(|(name, error)| (name, NEVec::new(error))).chain(unchanged).collect(), users: waiting.into_iter().chain(refused).collect() }
    }

    async fn change_bucket(&self, name: &str, plan: Result<BucketPlan, ProviderError>) -> Result<(), NEVec<ProviderError>> {
        let BucketPlan { differences, changes, .. } = plan.map_err(NEVec::new)?;
        differences?;
        stream::iter(changes.iter().map(Ok)).try_for_each(async |change| self.storage.change_bucket(name, change).await).await.map_err(NEVec::new)
    }

    async fn change_user(&self, name: &str, UserPlan { observed, desired, .. }: UserPlan<'_>) -> Result<(), ProviderError> {
        let deadline = Deadline::after(self.limit);
        let changing = async {
            match (desired, observed) {
                (None, None) => Ok(()),
                (None, Some(User { keys, .. })) => {
                    self.delete_keys(name, keys.keys().map(String::as_str)).await?;
                    self.users.delete(name).await
                }
                (Some((Grant { bucket, key, former, .. }, document)), observed) => {
                    OptionFuture::from(observed.is_none().then(|| self.users.create(name))).await.transpose()?;
                    let User { keys, policy } = observed.unwrap_or_default();
                    OptionFuture::from((policy.as_ref() != Some(&document)).then(|| self.users.put_policy(name, &document))).await.transpose()?;
                    self.exchange((name, &keys), (key, former), Some(bucket), deadline).await
                }
            }
        };
        ending(deadline, changing).await
    }

    // --- [KEYS]

    pub async fn rotate(&self, user: &str, bucket: &str, key: AccessKey<'_>, former: Option<&str>) -> Result<(), ProviderError> {
        let deadline = Deadline::after(self.limit);
        let rotating = async {
            let User { keys, .. } = self.users.find(user).await?.ok_or_else(|| self.storage.provider.refuse(user, Refusal::Absent))?;
            self.exchange((user, &keys), (key, former), Some(bucket), deadline).await
        };
        ending(deadline, rotating).await
    }

    #[cfg(feature = "docker")]
    pub(crate) async fn rotate_administrator(&self, root: &str, key: AccessKey<'_>, former: Option<AccessKey<'_>>) -> Result<(), ProviderError> {
        let deadline = Deadline::after(self.limit);
        let rotating = async {
            let keys = self.users.keys(root).await?;
            OptionFuture::from(former.map(|former| self.admit((root, &keys), former, None, deadline))).await.transpose()?;
            self.exchange((root, &keys), (key, former.map(|former| former.id)), None, deadline).await
        };
        ending(deadline, rotating).await
    }

    async fn issue(&self, user: &str, keys: &BTreeMap<String, StatusType>, key: AccessKey<'_>) -> Result<(), ProviderError> {
        match keys.get(key.id) {
            None => self.users.create_key(user, key).await,
            Some(StatusType::Active) => Ok(()),
            Some(_) => self.users.activate_key(user, key.id).await,
        }
    }

    async fn admit(&self, (user, keys): (&str, &BTreeMap<String, StatusType>), key: AccessKey<'_>, bucket: Option<&str>, deadline: Deadline) -> Result<(), ProviderError> {
        self.issue(user, keys, key).await?;
        let is_known = |answer: Result<(), ProviderError>| match answer {
            Err(unknown) if unknown.status() == Some(StatusCode::UNAUTHORIZED) => Ok(ControlFlow::Continue(unknown)),
            answer => answer.map(ControlFlow::Break),
        };
        self.ask((key, bucket), deadline, is_known).await
    }

    async fn exchange(&self, (user, keys): (&str, &BTreeMap<String, StatusType>), (key, former): (AccessKey<'_>, Option<&str>), bucket: Option<&str>, deadline: Deadline) -> Result<(), ProviderError> {
        self.admit((user, keys), key, bucket, deadline).await?;
        self.delete_keys(user, superseded(keys, key, former)).await
    }

    async fn delete_keys(&self, user: &str, keys: impl Iterator<Item = &str>) -> Result<(), ProviderError> {
        stream::iter(keys.map(Ok)).try_for_each(async |id| self.users.delete_key(user, id).await).await
    }

    async fn ask(
        &self,
        (key, bucket): (AccessKey<'_>, Option<&str>),
        deadline: Deadline,
        judge: impl Fn(Result<(), ProviderError>) -> Result<ControlFlow<(), ProviderError>, ProviderError>,
    ) -> Result<(), ProviderError> {
        const PAUSE: Duration = Duration::from_secs(1);
        let login = &self.storage.configured(|config| config.credentials_provider(key.credentials()));
        let asking = async || {
            let answer = match bucket {
                Some(bucket) => login.s3.list_objects_v2().bucket(bucket).max_keys(1).send().await.map(drop).map_err(login.read_error("list the bucket with its access key")),
                None => login.s3.list_buckets().max_buckets(1).send().await.map(drop).map_err(login.read_error("list the buckets with an access key")),
            };
            judge(answer).map(|judged| judged.map_continue(|reason| Pending { reason, after: Some(PAUSE) }))
        };
        deadline.poll(asking, |last| last.unwrap_or(ProviderError::TimedOut)).await
    }

    // --- [REMOVAL]

    pub async fn revoke(&self, user: &str, key: AccessKey<'_>) -> Result<(), ProviderError> {
        let deadline = Deadline::after(self.limit);
        let is_refused = |answer: Result<(), ProviderError>| match answer {
            Err(unknown) if unknown.status() == Some(StatusCode::UNAUTHORIZED) => Ok(ControlFlow::Break(())),
            Err(error) if error.status() != Some(StatusCode::FORBIDDEN) => Err(error),
            Ok(()) | Err(_) => Ok(ControlFlow::Continue(self.storage.provider.refuse(user, Refusal::State("the server still accepts its former access key")))),
        };
        let revoking = async {
            self.remove_user(user).await?;
            self.ask((key, None), deadline, is_refused).await
        };
        ending(deadline, revoking).await
    }

    pub async fn remove(&self, bucket: &str, users: impl IntoIterator<Item = &str>) -> Result<(), ProviderError> {
        stream::iter(users).map(Ok).try_for_each(async |user| self.remove_user(user).await).await?;
        present(self.storage.write("delete the bucket policy", self.storage.s3.delete_bucket_policy().bucket(bucket).send()).await)?;
        self.storage.empty(bucket).await?;
        self.storage.delete_bucket(bucket).await
    }

    async fn remove_user(&self, name: &str) -> Result<(), ProviderError> { self.change_user(name, UserPlan::new(self.users.find(name).await?, None)).await }
}

fn ending<T>(deadline: Deadline, work: impl Future<Output = Result<T, ProviderError>>) -> impl Future<Output = Result<T, ProviderError>> {
    let work = Box::pin(work);
    async move { deadline.run(work).await.unwrap_or_else(|| Err(ProviderError::TimedOut.unconfirmed())) }
}
