use std::sync::Arc;

use sqlx::postgres::PgConnectOptions;
use zirbana::hosting::HostedService;
use zirbana::names::VariableName;
use zirbana::provider::Store;
use zirbana_accounts::object_store::Bucket;
use zirbana_accounts::{Provider, Supplier};
use zirbana_object_storage::buckets::{self, backblaze};
use zirbana_object_storage::{Endpoint, ObjectStorage};
use zirbana_state::{Postgres, StateFailure};

use super::credentials::{self, Azure, Backblaze, Google, R2, R2Buckets, Secret, Spaces};
use super::{Accounts, lacking};
use crate::{DeploymentError, FailureClass, during};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn service_storage(&self, offering: &HostedService) -> Result<Option<Arc<dyn Supplier<buckets::Bucket>>>, DeploymentError> {
        let accounts = self.scope(offering.provider_scope().credential);
        let storage: Arc<dyn Supplier<buckets::Bucket>> = match offering {
            HostedService::AwsObjectStorage(spec) => Arc::new(ObjectStorage::open(Provider::Aws, accounts.aws(Some(&spec.region)).await?.config())),
            HostedService::CloudflareR2 {} => {
                let (account, endpoint, key) = accounts.login(R2Buckets).await?;
                Arc::new(buckets::cloudflare::Buckets::open(account, endpoint, key).await?)
            }
            HostedService::DigitaloceanSpaces(spec) => Arc::new(Endpoint::digitalocean(&spec.region).open(accounts.login(Spaces).await?)?),
            HostedService::AwsRds(_) | HostedService::AzurePostgres(_) | HostedService::DigitaloceanPostgres(_) | HostedService::GoogleCloudSql(_) | HostedService::NeonPostgres(_) => return Ok(None),
        };
        Ok(Some(storage))
    }

    pub(crate) async fn state_store(&self, store: &Store) -> Result<Arc<dyn zirbana_state::Store>, DeploymentError> {
        let Store::Postgres(spec) = store else {
            store.supports_conditional_writes().ok_or_else(|| StateFailure::Unconditional { store: store.to_string() })?;
            return Ok(Arc::new(self.signed_in(store, store.credential_scope()).await?.object_store()?));
        };
        let accounts = self.scope(store.credential_scope());
        let password = accounts.login(credentials::Postgres).await?;
        let options = spec.url.as_ref().as_str().parse::<PgConnectOptions>().map_err(|source| DeploymentError::reported(FailureClass::Refused, source).during(format!("open {store}")))?;
        Ok(Arc::new(Postgres::open(options.password(password)).await.map_err(StateFailure::from)?))
    }

    pub(crate) async fn bucket(&self, store: &Store, credential: Option<&VariableName>) -> Result<Bucket, DeploymentError> {
        let (accounts, name) = (self.scope(credential), store.name());
        Ok(match store {
            Store::Aws(spec) => accounts.aws(spec.region.as_ref().map(AsRef::as_ref)).await?.bucket(name).await?,
            Store::Azure(spec) => accounts.client(Azure).await?.bucket(&spec.account, name),
            Store::Backblaze(_) => backblaze::Buckets::open(accounts.login(Backblaze).await?).await?.bucket(name),
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2).await?;
                Bucket::s3(Provider::Cloudflare, endpoint, Endpoint::AUTOMATIC_REGION, key, name)
            }
            Store::Compatible(spec) => Bucket::s3(Provider::S3Compatible, spec.endpoint.as_ref().as_str(), &spec.region, accounts.login(credentials::S3).await?, name),
            Store::Google(_) => accounts.client(Google).await?.bucket(name),
            Store::Postgres(_) => return Err(lacking(store, "files, so it holds no archives")),
        })
    }

    pub(crate) async fn signed_in(&self, store: &Store, credential: Option<&VariableName>) -> Result<Bucket, DeploymentError> {
        let bucket = self.bucket(store, credential).await?;
        bucket.sign_in().await.map(|()| bucket).map_err(during(format_args!("sign in to {store} with {}", Secret::for_store(store, credential))))
    }
}
