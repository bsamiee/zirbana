use core::{fmt::Debug, iter, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::{config::timeout::TimeoutConfig, error::ProvideErrorMetadata};
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_types::SdkConfig;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use serde_json::{Value, json};
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_accounts::aws_sdk::{AccessKey, read_error, write_error};
use zirbana_accounts::{Deadline, Difference, Pending, Provider, ProviderError, Refusal, Status, present};

use self::{rustfs::Rustfs, seaweedfs::Seaweedfs};
use crate::buckets::{Bucket, BucketSpec, Change, Versions};
use crate::capabilities::Capabilities;
use crate::endpoint::{Endpoint, Engine};
use crate::s3::ObjectStorage;

// --- [MODULES] -------------------------------------------------------------------------

mod rustfs;
mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

pub const CREATE_ONLY: (&str, &str) = ("If-None-Match", "*");

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
trait Users: Debug + Send + Sync {
    async fn find(&self, name: &str) -> Result<Option<User>, ProviderError>;
    async fn create(&self, name: &str) -> Result<(), ProviderError>;
    async fn put_policy(&self, name: &str, policy: &Policy) -> Result<(), ProviderError>;
    async fn create_key(&self, name: &str, key: AccessKey<'_>) -> Result<(), ProviderError>;
    async fn delete_key(&self, name: &str, id: &str) -> Result<(), ProviderError>;
    async fn delete(&self, name: &str) -> Result<(), ProviderError>;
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
    Policy(&'request Policy),
    Revoked,
}

#[derive(Debug, Clone, Copy)]
pub struct Grant<'request> {
    pub bucket: &'request str,
    pub access: Access<'request> = Access::Write,
    pub key: AccessKey<'request>,
    pub former: Option<&'request str> = None,
}

impl Grant<'_> {
    fn policy(self, engine: Engine, is_locked: bool) -> Option<Policy> {
        const READ: &[&str] = &["s3:GetObject", "s3:ListBucket"];
        const PUT: &[&str] = &["s3:PutObject"];
        const UNFINISHED_UPLOADS: &[&str] = &["s3:AbortMultipartUpload", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts"];
        let resource = format!("arn:aws:s3:::{}", self.bucket);
        let allow = |actions: &[&[&str]], condition: Option<Value>| Statement {
            action: actions.concat().into_iter().map(str::to_owned).collect(),
            resource: vec![resource.clone(), format!("{resource}/*")],
            condition,
            ..Statement::default()
        };
        let statements = match (self.access, engine) {
            (Access::Revoked, _) => return None,
            (Access::Policy(policy), _) => return Some(policy.clone()),
            (Access::Read, _) => vec![allow(&[READ], None)],
            (Access::Write, _) if !is_locked => vec![allow(&[READ, PUT, UNFINISHED_UPLOADS, &["s3:DeleteObject", "s3:GetObjectTagging", "s3:PutObjectTagging"]], None)],
            (Access::Write | Access::Append, Engine::Seaweedfs) => vec![allow(&[READ, PUT, UNFINISHED_UPLOADS], None)],
            (Access::Write | Access::Append, Engine::Rustfs) => vec![
                allow(&[READ, UNFINISHED_UPLOADS], None),
                allow(&[PUT], Some(json!({ "StringEquals": { "s3:if-none-match": CREATE_ONLY.1 } }))),
                allow(&[PUT], Some(json!({ "Bool": { "s3:ObjectCreationOperation": "false" } }))),
            ],
        };
        Some(statements.into())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Desired<'request> {
    pub buckets: BTreeMap<&'request str, Management>,
    pub users: BTreeMap<&'request str, Option<Grant<'request>>>,
}

// --- [PLANS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct User {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Policy>,
}

#[derive(Debug)]
pub struct BucketPlan {
    pub observed: Option<Bucket>,
    pub changes: Vec<Change>,
}

impl BucketPlan {
    fn new(name: &str, management: &Management, observed: Option<Bucket>, capabilities: Capabilities) -> Result<Self, Refusal> {
        let spec = match (management, &observed) {
            (Management::Adopt(_), None) => return Err(Refusal::Absent),
            (Management::Create(spec) | Management::Adopt(spec), _) => Some(spec),
            (Management::Relinquish, _) => None,
        };
        let changes = observed.as_ref().unwrap_or(&Bucket { .. }).changes(name, spec, capabilities)?;
        Ok(Self { observed, changes })
    }

    pub fn deletes_objects(&self) -> bool { self.observed.is_some() && self.changes.iter().any(|change| change.deletes_objects) }

    const fn creates_bucket(&self) -> bool { self.observed.is_none() && !self.changes.is_empty() }
}

#[derive(Debug)]
pub struct UserPlan<'request> {
    pub differences: Vec<Difference>,
    locked_bucket: Option<&'request str>,
    observed: Option<User>,
    grant: Option<Grant<'request>>,
    policy: Option<Policy>,
}

impl<'request> UserPlan<'request> {
    fn new(engine: Engine, observed: Option<User>, grant: Option<Grant<'request>>, is_locked: bool) -> Self {
        let (absent, policy) = (User::default(), grant.and_then(|grant| grant.policy(engine, is_locked)));
        let current = observed.as_ref().unwrap_or(&absent);
        let compared = match (grant, &policy) {
            (Some(Grant { key, former, .. }), Some(policy)) => vec![
                Difference::new("user", true, observed.is_some()),
                Difference::new("policy", policy, &current.policy),
                Difference::new("accessKey", StatusType::Active.as_str(), current.keys.get(key.id).map(StatusType::as_str)),
                Difference::new("otherAccessKeys", 0, superseded(&current.keys, key, former).count()),
            ],
            (..) => vec![Difference::new("user", false, observed.is_some())],
        };
        let differences = compared.into_iter().filter(|difference| difference.desired != difference.observed).collect();
        Self { differences, locked_bucket: grant.map(|grant| grant.bucket).filter(|_| is_locked), observed, grant, policy }
    }
}

#[derive(Debug)]
pub struct Plan<'request> {
    pub buckets: BTreeMap<&'request str, Result<BucketPlan, ProviderError>>,
    pub users: BTreeMap<&'request str, Result<UserPlan<'request>, ProviderError>>,
}

impl<'request> Plan<'request> {
    pub fn is_empty(&self) -> bool {
        self.buckets.values().all(|plan| plan.as_ref().is_ok_and(|plan| plan.changes.is_empty())) && self.users.values().all(|plan| plan.as_ref().is_ok_and(|plan| plan.differences.is_empty()))
    }

    pub fn locked_buckets(&self) -> impl Iterator<Item = &'request str> { self.users.values().flatten().filter_map(|plan| plan.locked_bucket) }
}

#[derive(Debug, Default)]
pub struct Failures<'request> {
    pub buckets: BTreeMap<&'request str, ProviderError>,
    pub users: BTreeMap<&'request str, ProviderError>,
}

impl Failures<'_> {
    pub fn into_errors(self) -> impl Iterator<Item = ProviderError> { iter::chain(self.buckets.into_values(), self.users.into_values()) }
}

// --- [CLIENT]

#[derive(Debug, Clone)]
pub struct Server {
    engine: Engine,
    storage: ObjectStorage,
    users: Arc<dyn Users>,
    limit: Duration,
}

impl Server {
    pub const LIMIT: Duration = Duration::from_secs(90);

    const PAUSE: Option<Duration> = Some(Duration::from_secs(1));

    pub fn new(engine: Engine, config: &SdkConfig) -> Self {
        let storage = ObjectStorage::open(engine.into(), config);
        let users: Arc<dyn Users> = match engine {
            Engine::Seaweedfs => Arc::new(Seaweedfs { storage: storage.clone(), client: aws_sdk_iam::Client::new(config) }),
            Engine::Rustfs => Arc::new(Rustfs(storage.clone())),
        };
        Self { engine, storage, users, limit: config.timeout_config().and_then(TimeoutConfig::operation_timeout).unwrap_or(Self::LIMIT) }
    }

    pub fn connect(engine: Engine, endpoint: &Endpoint, administrator: AccessKey<'_>, timeout: Duration) -> Result<Self, ProviderError> {
        let timeout = TimeoutConfig::builder().operation_timeout(timeout).build();
        Ok(Self::new(engine, &endpoint.config(administrator).http_client(endpoint.http_client(ProxyConfig::disabled())?).timeout_config(timeout).build()))
    }

    pub fn with_concurrency(self, concurrency: NonZero<usize>) -> Self { Self { storage: self.storage.with_concurrency(concurrency), ..self } }

    pub const fn storage(&self) -> &ObjectStorage { &self.storage }

    pub async fn user(&self, name: &str) -> Result<Option<User>, ProviderError> { self.users.find(name).await }

    pub async fn create_bucket(&self, name: &str) -> Result<(), ProviderError> {
        match self.storage.s3.create_bucket().bucket(name).send().await {
            Err(error) if error.code() == Some("BucketAlreadyOwnedByYou") => Ok(()),
            answer => answer.map(drop).map_err(write_error(self.storage.provider)),
        }
    }

    pub async fn plan<'request>(&self, desired: &Desired<'request>) -> Result<Plan<'request>, ProviderError> {
        let concurrency = self.storage.limits.concurrency.get();
        let present = self.storage.bucket_names().await?;
        let buckets = stream::iter(&desired.buckets).map(async |(&name, management)| {
            let reading = OptionFuture::from(present.get(name).map(|name| self.storage.bucket(name))).await.transpose();
            let planned = reading.map_err(ProviderError::unread(format_args!("bucket {name}"))).and_then(|bucket| {
                let observed = bucket.flatten().map(|bucket| bucket.observed);
                self.storage.require(name, BucketPlan::new(name, management, observed, self.storage.capabilities))
            });
            (name, planned)
        });
        let buckets = buckets.buffer_unordered(concurrency).collect::<BTreeMap<_, _>>().await;
        let exists = |bucket: &str| present.contains(bucket) || matches!(buckets.get(bucket), Some(Ok(plan)) if plan.creates_bucket());
        let users = stream::iter(&desired.users).map(async |(&name, grant)| {
            let planning = async {
                let is_locked = match grant.filter(|grant| grant.access != Access::Revoked).map(|grant| (grant.bucket, desired.buckets.get(grant.bucket))) {
                    None => false,
                    Some((bucket, _)) if !exists(bucket) => return Err(self.storage.provider.refuse(bucket, Refusal::Absent)),
                    Some((_, Some(Management::Create(spec) | Management::Adopt(spec)))) => spec.versions == Versions::Locked,
                    Some((bucket, Some(Management::Relinquish) | None)) =>
                        self.storage.retention(bucket).await.map_err(ProviderError::unread(format_args!("the lock of bucket {bucket}")))?.is_recorded(),
                };
                let observed = self.users.find(name).await.map_err(ProviderError::unread(format_args!("user {name}")))?;
                Ok(UserPlan::new(self.engine, observed, *grant, is_locked))
            };
            (name, planning.await)
        });
        let users = users.buffer_unordered(concurrency).collect().await;
        Ok(Plan { buckets, users })
    }

    pub async fn apply<'request>(&self, Plan { buckets, users }: Plan<'request>) -> Failures<'request> {
        let concurrency = self.storage.limits.concurrency;
        let created = buckets.iter().filter(|(_, plan)| plan.as_ref().is_ok_and(BucketPlan::creates_bucket)).map(|(name, _)| *name).collect::<BTreeSet<_>>();
        let buckets = failures(buckets.into_iter().map(async |(name, plan)| (name, async { self.change_bucket(name, plan?).await }.await)), concurrency).await;
        let changed = users.into_iter().map(async |(name, plan)| match plan {
            Ok(UserPlan { grant: Some(Grant { bucket, .. }), policy: Some(_), .. }) if created.contains(bucket) && buckets.contains_key(bucket) =>
                (name, Err(self.storage.provider.refuse(bucket, Refusal::Absent))),
            plan => (name, async { self.change_user(name, plan?).await }.await),
        });
        let users = failures(changed, concurrency).await;
        Failures { buckets, users }
    }

    pub async fn converge(&self, desired: &Desired<'_>) -> Result<(), ProviderError> { self.apply(self.plan(desired).await?).await.into_errors().next().map_or(Ok(()), Err) }

    pub async fn rotate(&self, user: &str, bucket: &str, key: AccessKey<'_>, former: Option<&str>) -> Result<(), ProviderError> {
        let rotating = async |deadline: Deadline| {
            let User { keys, .. } = self.users.find(user).await?.ok_or_else(|| self.storage.provider.refuse(user, Refusal::Absent))?;
            self.exchange(user, &keys, Grant { bucket, key, former, .. }, deadline).await
        };
        self.bounded(rotating).await
    }

    pub async fn remove(&self, bucket: &str, users: impl IntoIterator<Item = &str>) -> Result<(), ProviderError> {
        stream::iter(users).map(Ok).try_for_each(async |user| self.change_user(user, UserPlan::new(self.engine, self.users.find(user).await?, None, false)).await).await?;
        present(self.storage.write(self.storage.s3.delete_bucket_policy().bucket(bucket).send()).await)?;
        self.storage.empty(bucket).await?;
        self.storage.delete_bucket(bucket).await
    }

    async fn change_bucket(&self, name: &str, plan: BucketPlan) -> Result<(), ProviderError> {
        if plan.creates_bucket() {
            self.create_bucket(name).await?;
        }
        stream::iter(plan.changes.iter().map(Ok)).try_for_each(async |change| self.storage.change_bucket(name, change).await).await
    }

    async fn change_user(&self, name: &str, UserPlan { observed, grant, policy, .. }: UserPlan<'_>) -> Result<(), ProviderError> {
        let changing = async |deadline: Deadline| match (grant, policy) {
            (Some(grant), Some(policy)) => {
                if observed.is_none() {
                    self.users.create(name).await?;
                }
                let current = observed.unwrap_or_default();
                if current.policy.as_ref() != Some(&policy) {
                    self.users.put_policy(name, &policy).await?;
                }
                self.exchange(name, &current.keys, grant, deadline).await
            }
            (ended, _) => {
                if let Some(User { keys, .. }) = observed {
                    self.delete_keys(name, keys.keys().map(String::as_str)).await?;
                    self.users.delete(name).await?;
                }
                OptionFuture::from(ended.map(|Grant { key, .. }| self.require_refused(name, key, deadline))).await.unwrap_or(Ok(()))
            }
        };
        self.bounded(changing).await
    }

    fn bounded<T, Work: Future<Output = Result<T, ProviderError>>>(&self, work: impl FnOnce(Deadline) -> Work) -> impl Future<Output = Result<T, ProviderError>> {
        let deadline = Deadline::after(self.limit);
        let work = Box::pin(work(deadline));
        async move { deadline.run(work).await.unwrap_or_else(|| Err(ProviderError::TimedOut.unconfirmed())) }
    }

    async fn exchange(&self, user: &str, keys: &BTreeMap<String, StatusType>, Grant { bucket, key, former, .. }: Grant<'_>, deadline: Deadline) -> Result<(), ProviderError> {
        if keys.get(key.id) != Some(&StatusType::Active) {
            self.delete_keys(user, keys.keys().map(String::as_str).filter(|id| *id == key.id)).await?;
            self.users.create_key(user, key).await?;
        }
        let login = self.login(key);
        let listing = async || match login.s3.list_objects_v2().bucket(bucket).max_keys(1).send().await.map_err(read_error(login.provider)) {
            Err(unknown) if unknown.status() == Status::Unauthenticated => Ok(ControlFlow::Continue(Pending { reason: unknown, after: Self::PAUSE })),
            answer => answer.map(|_| ControlFlow::Break(())),
        };
        deadline.poll(listing, |last| last.unwrap_or(ProviderError::TimedOut)).await?;
        self.delete_keys(user, superseded(keys, key, former)).await
    }

    async fn require_refused(&self, user: &str, key: AccessKey<'_>, deadline: Deadline) -> Result<(), ProviderError> {
        let login = self.login(key);
        let entering = async || match login.s3.list_buckets().max_buckets(1).send().await.map_err(read_error(login.provider)) {
            Err(unknown) if unknown.status() == Status::Unauthenticated => Ok(ControlFlow::Break(())),
            Err(error) if error.status() != Status::Forbidden => Err(error),
            Ok(_) | Err(_) => Ok(ControlFlow::Continue(Pending { reason: login.provider.refuse(user, Refusal::State("the server still accepts its former access key")), after: Self::PAUSE })),
        };
        deadline.poll(entering, |last| last.unwrap_or(ProviderError::TimedOut)).await
    }

    async fn delete_keys(&self, user: &str, keys: impl Iterator<Item = &str>) -> Result<(), ProviderError> {
        stream::iter(keys.map(Ok)).try_for_each(async |id| self.users.delete_key(user, id).await).await
    }

    fn login(&self, key: AccessKey<'_>) -> ObjectStorage { self.storage.configured(|config| config.credentials_provider(key.credentials())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn superseded<'keys>(keys: &'keys BTreeMap<String, StatusType>, key: AccessKey<'_>, former: Option<&str>) -> impl Iterator<Item = &'keys str> {
    keys.keys().map(String::as_str).filter(move |id| *id != key.id && Some(*id) != former)
}

async fn failures<'name>(work: impl IntoIterator<Item = impl Future<Output = (&'name str, Result<(), ProviderError>)>>, concurrency: NonZero<usize>) -> BTreeMap<&'name str, ProviderError> {
    stream::iter(work).buffer_unordered(concurrency.get()).filter_map(async |(key, done)| Some((key, done.err()?))).collect().await
}
