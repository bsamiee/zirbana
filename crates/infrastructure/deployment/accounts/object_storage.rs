use std::sync::Arc;

use sqlx::postgres::PgConnectOptions;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::VariableName;
use zirbana::provider::{self, Store};
use zirbana_accounts::object_store::Profile;
use zirbana_accounts::{ProviderError, Scope, Supplier, aws};
use zirbana_object_storage::buckets::{Bucket, backblaze};
use zirbana_object_storage::{Endpoint, ObjectStorage};
use zirbana_state::{Postgres, StateFailure};

use super::credentials::{self, Aws, Azure, Backblaze, Google, Login, R2, Secret};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn service_storage(&self, offering: &HostedService) -> Result<Option<Arc<dyn Supplier<Bucket>>>, AccountError> {
        let ServiceKind::Resource(ResourceKind::Bucket) = offering.terms().serves else { return Ok(None) };
        self.scope(offering.terms().credential).open(offering.into(), offering).await.map(Some)
    }

    pub(crate) async fn state_store(&self, store: &Store) -> Result<Option<Arc<dyn zirbana_state::Store>>, DeploymentError> {
        let (accounts, name) = (self.scope(store.credential_scope()), store.name());
        Ok(match store {
            Store::Aws(spec) => {
                let account = accounts.bucket_account(spec, store).await?;
                Some(Arc::new(accounts.issued(Aws, store, account.object_store(name, Profile::Interactive)).await?))
            }
            Store::Azure(spec) => {
                let client = accounts.client(Azure, store).await?;
                Some(Arc::new(accounts.issued(Azure, store, client.object_store(&spec.account, name, Profile::Interactive)).await?))
            }
            Store::Backblaze(_) => None,
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2, store)?;
                Some(Arc::new(key.object_store(endpoint, "auto", name, Profile::Interactive)?))
            }
            Store::Compatible(spec) => Some(Arc::new(accounts.login(credentials::S3, store)?.object_store(spec.endpoint.as_ref().as_str(), &spec.region, name, Profile::Interactive)?)),
            Store::Google(_) => {
                let client = accounts.client(Google, store).await?;
                Some(Arc::new(accounts.issued(Google, store, client.object_store(name, Profile::Interactive)).await?))
            }
            Store::Postgres(spec) => {
                let password = accounts.login(credentials::Postgres, store)?;
                let options = spec.url.as_ref().as_str().parse::<PgConnectOptions>().map_err(|source| AccountError::Unusable { target: store.to_string(), source: source.into() })?;
                Some(Arc::new(Postgres::open(options.password(password)).await.map_err(StateFailure::from)?))
            }
        })
    }

    pub(crate) async fn archive_store(&self, store: &Store, credential: Option<&VariableName>) -> Result<Option<zirbana_backup::Store>, DeploymentError> {
        let (accounts, name) = (self.scope(credential), store.name());
        let s3 = |storage| zirbana_backup::Store::s3(storage, name.to_owned());
        Ok(Some(match store {
            Store::Aws(spec) => {
                let account = accounts.bucket_account(spec, store).await?;
                accounts.issued(Aws, store, account.credentials()).await?;
                s3(ObjectStorage::aws(account.config(), account.location().clone()))
            }
            Store::Azure(spec) => {
                let client = accounts.client(Azure, store).await?;
                let objects = accounts.issued(Azure, store, client.object_store(&spec.account, name, Profile::Transfer)).await?;
                zirbana_backup::Store::azure(Arc::new(objects), &client.blob_endpoint(&spec.account), name, client.credential())?
            }
            Store::Backblaze(_) => s3(backblaze::Buckets::open(accounts.login(Backblaze, store)?).await?.storage),
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2, store)?;
                s3(ObjectStorage::cloudflare(endpoint, key))
            }
            Store::Compatible(spec) => s3(ObjectStorage::compatible(&Endpoint::compatible(spec.endpoint.as_ref().as_str(), &spec.region), accounts.login(credentials::S3, store)?)),
            Store::Google(_) => {
                let client = accounts.client(Google, store).await?;
                let objects = accounts.issued(Google, store, client.object_store(name, Profile::Transfer)).await?;
                zirbana_backup::Store::google(Arc::new(objects), name, client)
            }
            Store::Postgres(_) => return Ok(None),
        }))
    }

    async fn bucket_account(&self, spec: &provider::aws::S3, store: &Store) -> Result<aws::Account, AccountError> {
        let region = match &spec.region {
            Some(region) => region.to_string(),
            None => self.aws(None, store).await?.bucket_region(&spec.bucket).await?,
        };
        self.aws(Some(&region), store).await
    }

    async fn issued<L: Login, T>(&self, _: L, store: &Store, opening: impl Future<Output = Result<T, ProviderError>>) -> Result<T, AccountError> {
        let refused = |source: ProviderError| AccountError::Unissued { target: store.to_string(), credential: Secret::credential(self.prefix.as_ref(), L::SETS), source: source.into() };
        opening.await.map_err(refused)
    }
}
