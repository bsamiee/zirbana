use std::sync::Arc;

use secrecy::SecretString;
use sqlx::postgres::PgConnectOptions;
use url::Url;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::VariableName;
use zirbana::provider::{self, Store};
use zirbana_accounts::object_store::Profile;
use zirbana_accounts::{Provider, ProviderError, Scope, Supplier, aws, aws_sdk::AccessKey, azure::STORAGE_SCOPE, google};
use zirbana_backup::{Storage, StorageControl};
use zirbana_object_storage::buckets::{Bucket, backblaze};
use zirbana_object_storage::{AddressingStyle, Endpoint, ObjectStorage};
use zirbana_postgres::pgbackrest::{self, AzureLogin, GoogleLogin, S3Login, UriStyle};
use zirbana_state::{Postgres, StateFailure};

use super::credentials::{self, Aws, Azure, Backblaze, Google, GoogleCredential, Login, R2, Secret};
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
                accounts.issued(Azure, store, client.token(STORAGE_SCOPE)).await?;
                zirbana_backup::Store::azure(&client.blob_endpoint(&spec.account), name, client.credential())?
            }
            Store::Backblaze(_) => s3(backblaze::Buckets::open(accounts.login(Backblaze, store)?).await?.storage),
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2, store)?;
                s3(ObjectStorage::cloudflare(endpoint, key))
            }
            Store::Compatible(spec) => s3(ObjectStorage::compatible(&Endpoint::compatible(spec.endpoint.as_ref().as_str(), &spec.region), accounts.login(credentials::S3, store)?)),
            Store::Google(_) => {
                let client = accounts.client(Google, store).await?;
                accounts.issued(Google, store, client.token()).await?;
                let storage = Storage::builder().with_credentials(client.credentials()).build().await.map_err(ProviderError::sdk(Provider::Google, "open Google Cloud Storage"))?;
                zirbana_backup::Store::google(name, storage, client.open(StorageControl::builder()).await?)
            }
            Store::Postgres(_) => return Ok(None),
        }))
    }

    pub(crate) async fn access_key(&self, store: &Store) -> Result<Option<(Endpoint, String, SecretString)>, DeploymentError> {
        let accounts = self.scope(store.credential_scope());
        let lasting = |endpoint: Endpoint, AccessKey { id, secret, session_token }: AccessKey<'_>| session_token.is_none().then(|| (endpoint, id.to_owned(), secret.into()));
        Ok(match store {
            Store::Aws(spec) => match accounts.login(Aws, store)? {
                aws::Credential::Key(key) => lasting(Endpoint::aws(&accounts.bucket_region(spec, store).await?)?, key),
                aws::Credential::Environment | aws::Credential::WebIdentity { .. } | aws::Credential::AssumeRole { .. } => None,
            },
            Store::Backblaze(_) => {
                let key = accounts.login(Backblaze, store)?;
                lasting(backblaze::Buckets::open(key).await?.endpoint, key)
            }
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2, store)?;
                lasting(Endpoint::cloudflare(endpoint), key)
            }
            Store::Compatible(spec) => lasting(Endpoint::compatible(spec.endpoint.as_ref().as_str(), &spec.region), accounts.login(credentials::S3, store)?),
            Store::Azure(_) | Store::Google(_) | Store::Postgres(_) => None,
        })
    }

    pub(crate) async fn pgbackrest_store(&self, store: &Store, credential: Option<&VariableName>) -> Result<pgbackrest::Store, DeploymentError> {
        const GOOGLE: &str = "https://storage.googleapis.com";
        let (accounts, bucket) = (self.scope(credential), store.name().to_owned());
        let refused = |reason: &str| DeploymentError::Destination { name: store.to_string(), reason: format!("pgBackRest writes continuous archives and {reason}") };
        let address = |url: &str| url.parse::<Url>().map_err(|source| AccountError::Unusable { target: store.to_string(), source: source.into() });
        let lasting = |AccessKey { id, secret, session_token }: AccessKey<'_>| match session_token {
            None => Ok(S3Login::AccessKey { id: id.into(), secret: secret.into(), token: None }),
            Some(_) => Err(refused("keeps its login on the server, where a session token ends. Supply an access key without one")),
        };
        let s3 = |Endpoint { url, region, addressing, .. }: Endpoint, login| {
            let uri_style = match addressing {
                AddressingStyle::VirtualHosted if !bucket.contains('.') => UriStyle::Host,
                AddressingStyle::VirtualHosted | AddressingStyle::Path => UriStyle::Path,
            };
            Ok::<_, DeploymentError>(pgbackrest::Store::S3 { endpoint: address(&url)?, region, bucket: bucket.clone(), uri_style, login })
        };
        match store {
            Store::Aws(spec) => {
                let endpoint = Endpoint::aws(&accounts.bucket_region(spec, store).await?)?;
                let login = match accounts.login(Aws, store)? {
                    aws::Credential::Key(key) => lasting(key),
                    aws::Credential::Environment => Ok(S3Login::InstanceRole),
                    aws::Credential::WebIdentity { .. } | aws::Credential::AssumeRole { .. } => Err(refused("cannot take on a role by itself. Supply an access key, or give the role to the machine")),
                };
                s3(endpoint, login?)
            }
            Store::Azure(spec) => {
                let is_ambient = Secret::for_store(store, credential).supplied(&self.credentials).is_none();
                is_ambient.ok_or_else(|| refused("reads no login of Microsoft Entra ID. Give the machine a managed identity, and supply no credential"))?;
                let endpoint = address(&accounts.client(Azure, store).await?.blob_endpoint(&spec.account))?;
                Ok(pgbackrest::Store::Azure { endpoint, account: spec.account.to_string(), container: bucket, login: AzureLogin::ManagedIdentity })
            }
            Store::Backblaze(_) => {
                let key = accounts.login(Backblaze, store)?;
                s3(backblaze::Buckets::open(key).await?.endpoint, lasting(key)?)
            }
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.login(R2, store)?;
                s3(Endpoint::cloudflare(endpoint), lasting(key)?)
            }
            Store::Compatible(spec) => s3(Endpoint::compatible(spec.endpoint.as_ref().as_str(), &spec.region), lasting(accounts.login(credentials::S3, store)?)?),
            Store::Google(_) => {
                let login = match accounts.login(GoogleCredential, store)? {
                    google::Credential::ServiceAccount(key) => Ok(GoogleLogin::ServiceAccount(key.into())),
                    google::Credential::ApplicationDefault => Ok(GoogleLogin::Instance),
                    google::Credential::ExternalAccount(_) => Err(refused("cannot use every external account. Supply the key of a service account, or give the account to the machine")),
                };
                Ok(pgbackrest::Store::Google { endpoint: address(GOOGLE)?, bucket, login: login? })
            }
            Store::Postgres(_) => Err(AccountError::Unavailable { target: store.to_string(), missing: "files, so it holds no archives" }.into()),
        }
    }

    async fn bucket_account(&self, spec: &provider::aws::S3, store: &Store) -> Result<aws::Account, AccountError> { self.aws(Some(&self.bucket_region(spec, store).await?), store).await }

    async fn bucket_region(&self, spec: &provider::aws::S3, store: &Store) -> Result<String, AccountError> {
        match &spec.region {
            Some(region) => Ok(region.to_string()),
            None => Ok(self.aws(None, store).await?.bucket_region(&spec.bucket).await?),
        }
    }

    async fn issued<L: Login, T>(&self, _: L, store: &Store, opening: impl Future<Output = Result<T, ProviderError>>) -> Result<T, AccountError> {
        let refused = |source: ProviderError| AccountError::Unissued { target: store.to_string(), credential: Secret::credential(self.prefix.as_ref(), L::SETS), source: source.into() };
        opening.await.map_err(refused)
    }
}
