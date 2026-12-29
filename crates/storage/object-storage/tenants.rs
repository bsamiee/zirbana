use core::{fmt::Debug, future::ready, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::{config::Builder, config::timeout::TimeoutConfig, error::ProvideErrorMetadata};
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, aws_sdk::AccessKey};

use self::{rustfs::Rustfs, seaweedfs::Seaweedfs};
use crate::buckets::{Bucket, BucketChange, BucketSpec};
use crate::s3::{ObjectStorage, compatible_config};

// --- [MODULES] -------------------------------------------------------------------------

pub mod rustfs;
pub mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::S3Compatible;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Seaweedfs,
    Rustfs,
}

impl Engine {
    #[must_use]
    pub fn healthcheck(self, port: NonZero<u16>) -> NEVec<String> {
        let path = match self {
            Self::Seaweedfs => "healthz",
            Self::Rustfs => "health/ready",
        };
        let address = format!("http://{}:{port}/{path}", Ipv4Addr::LOCALHOST);
        ["curl", "--fail", "--silent", "--show-error", address.as_str()].map(str::to_owned).into_nonempty_vec()
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct UserIdentity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

impl UserIdentity {
    fn issue<'key>(held: Option<&Self>, key: AccessKey<'key>) -> Option<UserChange<'key>> {
        match held.and_then(|user| user.keys.get(key.id)) {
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

#[derive(Debug, Clone, Copy)]
pub struct Grant<'request> {
    pub key: AccessKey<'request>,
    pub former: Option<&'request str> = None,
    pub spec: &'request BucketSpec,
    pub manage_bucket: bool = true,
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

#[derive(Debug, Default)]
pub struct Tenant {
    pub bucket: Option<Bucket>,
    pub user: Option<UserIdentity>,
}

impl Tenant {
    pub fn plan<'grant>(&self, Tenancy { bucket, .. }: Tenancy<'_>, desired: Option<Grant<'grant>>) -> Result<Vec<TenantChange<'grant>>, NEVec<ProviderError>> {
        let settings = match desired {
            Some(Grant { manage_bucket: false, .. }) => Vec::new(),
            _ => self.bucket.as_ref().unwrap_or(&Bucket { .. }).changes(bucket, desired.map(|grant| grant.spec), PROVIDER)?,
        };
        let settings = settings.into_iter().map(TenantChange::ChangeBucket);
        let kept = desired.map_or_default(|grant| [Some(grant.key.id), grant.former]);
        let held = self.user.iter().flat_map(|user| user.keys.keys());
        let retired = held.filter(|id| !kept.contains(&Some(id.as_str()))).map(|id| TenantChange::ChangeUser(UserChange::DeleteKey(id.clone()))).collect::<Vec<_>>();
        let user = self.user.as_ref();
        Ok(match desired {
            None => iter::chain(retired, user.map(|_| TenantChange::ChangeUser(UserChange::Delete))).chain(settings).collect(),
            Some(Grant { key, spec, manage_bucket, .. }) => {
                let unlocked = ["s3:DeleteObject", "s3:GetObjectTagging", "s3:PutObjectTagging"].into_iter().filter(|_| !spec.append_only);
                let actions = iter::chain(["s3:GetObject", "s3:PutObject", "s3:ListBucket"], unlocked).collect::<Vec<_>>();
                let resource = format!("arn:aws:s3:::{bucket}");
                let policy = json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [resource, format!("{resource}/*")] }] });
                let made = (self.bucket.is_none() && manage_bucket).then_some(TenantChange::CreateBucket);
                let joined = user.is_none().then_some(UserChange::Create);
                let allowed = (user.and_then(|user| user.policy.as_ref()) != Some(&policy)).then_some(UserChange::PutPolicy(policy));
                let issued = UserIdentity::issue(user, key);
                let confirmed = (!retired.is_empty()).then_some(TenantChange::ConfirmAccess(key));
                let login = [joined, allowed, issued].into_iter().flatten().map(TenantChange::ChangeUser);
                iter::chain(made, login).chain(settings).chain(confirmed).chain(retired).collect()
            }
        })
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
    storage: ObjectStorage,
    users: Arc<dyn Users>,
}

impl Server {
    #[must_use]
    pub fn new(engine: Engine, config: &SdkConfig) -> Self {
        let storage = ObjectStorage::from(aws_sdk_s3::Client::from_conf(Builder::from(config).force_path_style(true).build()));
        #[cfg(feature = "transfers")]
        let storage = ObjectStorage {
            store: match engine {
                Engine::Seaweedfs => crate::BucketStore::Seaweedfs,
                Engine::Rustfs => crate::BucketStore::Rustfs,
            },
            ..storage
        };
        let users: Arc<dyn Users> = match engine {
            Engine::Seaweedfs => Arc::new(Seaweedfs { storage: storage.clone(), client: aws_sdk_iam::Client::new(config) }),
            Engine::Rustfs => Arc::new(Rustfs(storage.clone())),
        };
        Self { storage, users }
    }

    #[must_use]
    pub fn connect(engine: Engine, endpoint: &str, region: &str, administrator: AccessKey<'_>, timeout: Duration) -> Self {
        let direct = aws_smithy_http_client::Builder::new().tls_provider(aws_smithy_http_client::tls::Provider::Rustls(CryptoMode::AwsLc)).build_https();
        let timeout = TimeoutConfig::builder().operation_timeout(timeout).build();
        Self::new(engine, &compatible_config(endpoint, region, administrator).http_client(direct).timeout_config(timeout).build())
    }

    #[must_use]
    pub const fn storage(&self) -> &ObjectStorage { &self.storage }

    pub async fn rotate(&self, tenancy: Tenancy<'_>, key: AccessKey<'_>, retire: Option<&str>) -> Result<bool, ProviderError> {
        let Some(held) = self.users.identity(tenancy.user).await? else { return Ok(false) };
        let issue = UserIdentity::issue(Some(&held), key);
        OptionFuture::from(issue.as_ref().map(|change| self.users.change(tenancy.user, change))).await.transpose()?;
        self.change(tenancy, &TenantChange::ConfirmAccess(key)).await?;
        let retire = held.retire(key, retire);
        OptionFuture::from(retire.as_ref().map(|change| self.users.change(tenancy.user, change))).await.transpose().map(|_| true)
    }

    pub async fn observe<'name>(
        &self,
        tenancies: impl IntoIterator<Item = Tenancy<'name>>,
        concurrency: NonZero<usize>,
    ) -> Result<BTreeMap<Tenancy<'name>, Result<Tenant, ProviderError>>, ProviderError> {
        let buckets = self.storage.bucket_names().await?;
        let observed = stream::iter(tenancies).map(async |tenancy| {
            let Tenancy { user, bucket } = tenancy;
            let found = OptionFuture::from(buckets.contains(bucket).then(|| self.storage.bucket(bucket)));
            let (found, identity) = join(found, self.users.identity(user)).await;
            let tenant = found.transpose().and_then(|found| Ok(Tenant { bucket: found.flatten().map(|found| found.observed), user: identity? }));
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
        let Self { storage, users } = self;
        match change {
            TenantChange::CreateBucket => match storage.s3.create_bucket().bucket(bucket).send().await {
                Err(error) if error.code() == Some("BucketAlreadyOwnedByYou") => Ok(()),
                answer => answer.map(drop).map_err(storage.write_error("create the bucket")),
            },
            TenantChange::ChangeBucket(change) => storage.change_bucket(bucket, change).await,
            TenantChange::ChangeUser(change) => users.change(user, change).await,
            TenantChange::ConfirmAccess(key) => {
                let login = Builder::new().credentials_provider(key.credentials());
                let listed = storage.s3.list_objects_v2().bucket(bucket).max_keys(1).customize().config_override(login).send().await;
                listed.map(drop).map_err(storage.read_error("list the bucket with the access key"))
            }
        }
    }
}
