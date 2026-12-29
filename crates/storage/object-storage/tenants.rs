use core::{error::Error, fmt::Debug, future::ready, iter, num::NonZero, ops::ControlFlow, time::Duration};
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::{Client, config::Builder, config::timeout::TimeoutConfig, error::ProvideErrorMetadata, error::SdkError};
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use futures::future::{OptionFuture, join};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use zirbana_accounts::{Deadline, Pending, Provider, ProviderError, Refusal, aws_sdk::AccessKey};

use self::{rustfs::Rustfs, seaweedfs::Seaweedfs};
use crate::buckets::{Bucket, BucketChange, BucketSpec, Capabilities, Enforcement};
use crate::endpoint::Endpoint;
use crate::objects::ObjectProperty;
use crate::s3::ObjectStorage;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod rustfs;
mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

pub const CREATE_ONLY: (&str, &str) = ("If-None-Match", "*");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Seaweedfs,
    Rustfs,
}

impl Engine {
    pub const CAPABILITIES: Capabilities =
        Capabilities { conditional_writes: Enforcement::Supported, conditional_deletes: Enforcement::Supported, missing_properties: &[ObjectProperty::EventHold], .. };

    #[must_use]
    pub const fn requires_create_only(self) -> bool {
        match self {
            Self::Seaweedfs => false,
            Self::Rustfs => true,
        }
    }
}

impl From<Engine> for Provider {
    fn from(engine: Engine) -> Self {
        match engine {
            Engine::Seaweedfs => Self::Seaweedfs,
            Engine::Rustfs => Self::Rustfs,
        }
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct UserIdentity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

impl UserIdentity {
    fn issue<'key>(&self, key: AccessKey<'key>) -> Option<UserChange<'key>> {
        match self.keys.get(key.id) {
            None => Some(UserChange::CreateKey(key)),
            Some(StatusType::Active) => None,
            Some(_) => Some(UserChange::ActivateKey(key.id)),
        }
    }

    fn retire(&self, key: AccessKey<'_>, retire: Option<&str>) -> Option<UserChange<'static>> {
        retire.filter(|id| *id != key.id && self.keys.contains_key(*id)).map(|id| UserChange::DeleteKey(id.to_owned()))
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy)]
pub struct Grant<'request> {
    pub key: AccessKey<'request>,
    pub access: Access = Access::Write,
    pub former: Option<&'request str> = None,
    pub spec: &'request BucketSpec,
    pub manage_bucket: bool = true,
}

impl Grant<'_> {
    fn policy(&self, engine: Engine, bucket: &str) -> Value {
        let resource = format!("arn:aws:s3:::{bucket}");
        let resources = json!([resource, format!("{resource}/*")]);
        let allow = |actions: &[&str], condition: Option<Value>| {
            let grant = [("Effect", json!("Allow")), ("Action", json!(actions)), ("Resource", resources.clone())];
            Value::from_iter(grant.into_iter().chain(condition.map(|condition| ("Condition", condition))))
        };
        let statements = match (self.access, self.spec.append_only, engine.requires_create_only()) {
            (Access::Read, ..) => vec![allow(&["s3:GetObject", "s3:ListBucket"], None)],
            (Access::Write, false, _) => vec![allow(&["s3:GetObject", "s3:PutObject", "s3:ListBucket", "s3:DeleteObject", "s3:GetObjectTagging", "s3:PutObjectTagging"], None)],
            (Access::Write, true, false) => vec![allow(&["s3:GetObject", "s3:PutObject", "s3:ListBucket"], None)],
            (Access::Write, true, true) => vec![
                allow(&["s3:GetObject", "s3:ListBucket"], None),
                allow(&["s3:PutObject"], Some(json!({ "StringEquals": { "s3:if-none-match": CREATE_ONLY.1 } }))),
                allow(&["s3:PutObject"], Some(json!({ "Bool": { "s3:ObjectCreationOperation": "false" } }))),
            ],
        };
        json!({ "Version": "2012-10-17", "Statement": statements })
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TenantChange<'grant> {
    CreateBucket,
    ChangeBucket(BucketChange),
    ChangeUser(UserChange<'grant>),
    ConfirmAccess(AccessKey<'grant>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserChange<'grant> {
    Create,
    PutPolicy(Value),
    CreateKey(AccessKey<'grant>),
    ActivateKey(&'grant str),
    DeleteKey(String),
    Delete,
}

// --- [TENANTS]

#[derive(Debug)]
pub struct Tenant {
    pub engine: Engine,
    pub bucket: Option<Bucket>,
    pub user: Option<UserIdentity>,
}

impl Tenant {
    pub fn plan<'grant>(&self, Tenancy { bucket, .. }: Tenancy<'_>, desired: Option<Grant<'grant>>) -> Result<Vec<TenantChange<'grant>>, NEVec<ProviderError>> {
        let settings = match desired {
            Some(Grant { manage_bucket: false, .. }) if self.bucket.is_none() => return Err(NEVec::new(Provider::from(self.engine).refuse(bucket, Refusal::Absent))),
            Some(Grant { manage_bucket: false, .. }) => Vec::new(),
            _ => self.bucket.as_ref().unwrap_or(&Bucket { .. }).changes(bucket, desired.map(|grant| grant.spec), self.engine.into(), Engine::CAPABILITIES)?,
        };
        let settings = settings.into_iter().map(TenantChange::ChangeBucket);
        let granted = desired.map_or_default(|grant| [Some(grant.key.id), grant.former]);
        let keys = self.user.iter().flat_map(|user| user.keys.keys());
        let retired = keys.filter(|id| !granted.contains(&Some(id.as_str()))).map(|id| TenantChange::ChangeUser(UserChange::DeleteKey(id.clone()))).collect::<Vec<_>>();
        let Some(grant) = desired else {
            let removed = self.user.as_ref().map(|_| TenantChange::ChangeUser(UserChange::Delete));
            return Ok(iter::chain(retired, removed).chain(settings).collect());
        };
        let absent = UserIdentity::default();
        let user = self.user.as_ref().unwrap_or(&absent);
        let policy = grant.policy(self.engine, bucket);
        let created = self.bucket.is_none().then_some(TenantChange::CreateBucket);
        let login = [self.user.is_none().then_some(UserChange::Create), (user.policy.as_ref() != Some(&policy)).then_some(UserChange::PutPolicy(policy)), user.issue(grant.key)];
        let login = login.into_iter().flatten().map(TenantChange::ChangeUser);
        Ok(iter::chain(created, login).chain(settings).chain([TenantChange::ConfirmAccess(grant.key)]).chain(retired).collect())
    }
}

// --- [SERVERS]

#[async_trait]
trait Users: Debug + Send + Sync {
    async fn identity(&self, name: &str) -> Result<Option<UserIdentity>, ProviderError>;

    async fn change(&self, name: &str, change: &UserChange<'_>) -> Result<(), ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Server {
    engine: Engine,
    storage: ObjectStorage,
    users: Arc<dyn Users>,
}

impl Server {
    #[must_use]
    pub fn new(engine: Engine, config: &SdkConfig) -> Self {
        let client = Client::from_conf(Builder::from(config).force_path_style(true).build());
        let storage = ObjectStorage { provider: engine.into(), capabilities: Engine::CAPABILITIES, ..ObjectStorage::from(client) };
        let users: Arc<dyn Users> = match engine {
            Engine::Seaweedfs => Arc::new(Seaweedfs { storage: storage.clone(), client: aws_sdk_iam::Client::new(config) }),
            Engine::Rustfs => Arc::new(Rustfs(storage.clone())),
        };
        Self { engine, storage, users }
    }

    #[must_use]
    pub fn connect(engine: Engine, endpoint: &Endpoint, administrator: AccessKey<'_>, timeout: Duration) -> Self {
        let direct = aws_smithy_http_client::Builder::new().tls_provider(aws_smithy_http_client::tls::Provider::Rustls(CryptoMode::AwsLc)).build_https();
        let timeout = TimeoutConfig::builder().operation_timeout(timeout).build();
        Self::new(engine, &endpoint.config(administrator).http_client(direct).timeout_config(timeout).build())
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }

    pub async fn rotate(&self, tenancy: Tenancy<'_>, key: AccessKey<'_>, retire: Option<&str>) -> Result<bool, ProviderError> {
        let Some(user) = self.users.identity(tenancy.user).await? else { return Ok(false) };
        let issued = user.issue(key).map(TenantChange::ChangeUser);
        let retired = user.retire(key, retire).map(TenantChange::ChangeUser);
        let changes = iter::chain(issued, [TenantChange::ConfirmAccess(key)]).chain(retired).collect::<Vec<_>>();
        self.run(tenancy, &changes).await.map(|()| true).map_err(|(_, error)| error)
    }

    pub async fn observe<'name>(
        &self,
        tenancies: impl IntoIterator<Item = Tenancy<'name>>,
        concurrency: NonZero<usize>,
    ) -> Result<BTreeMap<Tenancy<'name>, Result<Tenant, ProviderError>>, ProviderError> {
        let buckets = self.storage.bucket_names().await?;
        let observed = stream::iter(tenancies).map(async |tenancy| {
            let Tenancy { user, bucket } = tenancy;
            let reading = OptionFuture::from(buckets.get(bucket).map(|name| self.storage.bucket(name)));
            let (settings, identity) = join(reading, self.users.identity(user)).await;
            let tenant = settings.transpose().and_then(|settings| Ok(Tenant { engine: self.engine, bucket: settings.flatten().map(|bucket| bucket.observed), user: identity? }));
            (tenancy, tenant.map_err(ProviderError::unread(format_args!("bucket {bucket} with user {user}"))))
        });
        Ok(observed.buffer_unordered(concurrency.get()).collect().await)
    }

    pub async fn apply<'change>(
        &self,
        changes: &'change BTreeMap<Tenancy<'change>, Vec<TenantChange<'change>>>,
        concurrency: NonZero<usize>,
    ) -> BTreeMap<Tenancy<'change>, (&'change TenantChange<'change>, ProviderError)> {
        stream::iter(changes)
            .map(async |(&tenancy, planned)| self.run(tenancy, planned).await.err().map(|stopped| (tenancy, stopped)))
            .buffer_unordered(concurrency.get())
            .filter_map(ready)
            .collect()
            .await
    }

    async fn run<'change, 'grant>(&self, tenancy: Tenancy<'_>, changes: &'change [TenantChange<'grant>]) -> Result<(), (&'change TenantChange<'grant>, ProviderError)> {
        stream::iter(changes.iter().map(Ok)).try_for_each(async |change| self.change(tenancy, change).await.map_err(|error| (change, error))).await
    }

    async fn change(&self, Tenancy { user, bucket }: Tenancy<'_>, change: &TenantChange<'_>) -> Result<(), ProviderError> {
        let Self { storage, users, .. } = self;
        match change {
            TenantChange::CreateBucket => match storage.s3.create_bucket().bucket(bucket).send().await {
                Err(error) if error.code() == Some("BucketAlreadyOwnedByYou") => Ok(()),
                answer => answer.map(drop).map_err(storage.write_error("create the bucket")),
            },
            TenantChange::ChangeBucket(change) => storage.change_bucket(bucket, change).await,
            TenantChange::ChangeUser(change) => users.change(user, change).await,
            TenantChange::ConfirmAccess(key) => storage.confirm_key(*key, "list the bucket with its access key", |s3| s3.list_objects_v2().bucket(bucket).max_keys(1).send()).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(crate) async fn confirm_key<T, E, Asking>(&self, key: AccessKey<'_>, operation: &'static str, ask: impl Fn(&Client) -> Asking) -> Result<(), ProviderError>
    where
        E: ProvideErrorMetadata + Error + Send + Sync + 'static,
        Asking: Future<Output = Result<T, SdkError<E>>>,
    {
        const LIMIT: Duration = Duration::from_secs(90);
        const PAUSE: Duration = Duration::from_secs(1);
        let (login, refused) = (self.configured(|config| config.credentials_provider(key.credentials())), self.read_error(operation));
        let asking = || {
            ask(&login.s3).map(|answer| match answer {
                Err(error) if error.code() == Some("InvalidAccessKeyId") => Ok(ControlFlow::Continue(Pending { reason: refused(error), after: Some(PAUSE) })),
                answer => answer.map(|_| ControlFlow::Break(())).map_err(&refused),
            })
        };
        Deadline::after(LIMIT).poll(asking, |last| last.unwrap_or(ProviderError::TimedOut)).await
    }
}
