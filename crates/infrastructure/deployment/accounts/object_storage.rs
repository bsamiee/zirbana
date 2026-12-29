use core::{fmt, time::Duration};
use std::{borrow::Cow, sync::Arc, time::SystemTime};

use async_trait::async_trait;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use jiff::{SignedDuration, Timestamp};
use object_store::aws::{AmazonS3Builder, AwsCredential, resolve_bucket_region};
use object_store::azure::{AzureCredential, MicrosoftAzureBuilder};
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use object_store::{BackoffConfig, ClientOptions, CredentialProvider, ObjectStore, RetryConfig};
use sqlx::postgres::PgConnectOptions;
use tokio::sync::Mutex;
use zirbana::names::VariableName;
use zirbana::{hosting::HostedService, provider::Store};
use zirbana_accounts::{Location, Provider, ProviderError, Supplier, aws, aws_sdk::AccessKey, azure, google, object_store::RedactingConnector};
use zirbana_backup::{Objects, S3};
use zirbana_object_storage::buckets::{Bucket, backblaze, cloudflare};
use zirbana_object_storage::{AddressingStyle, ObjectStorage};
use zirbana_state::{Postgres, StateFailure};

use super::credentials::{self, AWS, AZURE, BACKBLAZE, CredentialSets, GOOGLE, Login, POSTGRES, R2, R2_BUCKETS, SPACES, Secret};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Opened {
    pub state: Option<Arc<dyn zirbana_state::Store>>,
    pub archives: Option<Arc<dyn zirbana_backup::Store>>,
}

impl Opened {
    fn bucket(name: &str, storage: ObjectStorage, endpoint: &str, region: &str, credentials: Arc<SharedCredentials>) -> Result<Self, StateFailure> {
        let state = AmazonS3Builder::new().with_bucket_name(name).with_endpoint(endpoint).with_region(region).with_allow_http(true).with_credentials(credentials);
        let state = state.with_http_connector(RedactingConnector).build()?;
        Ok(Self { state: Some(Arc::new(state)), archives: Some(Arc::new(S3 { storage, bucket: name.to_owned() })) })
    }

    fn objects<S: ObjectStore>(
        build: impl Fn(ClientOptions, RetryConfig) -> object_store::Result<S>,
        archives: impl FnOnce(Arc<dyn ObjectStore>) -> Result<Objects, ProviderError>,
    ) -> Result<Self, DeploymentError> {
        let transfers = ClientOptions::new().with_timeout_disabled();
        let resumed = RetryConfig { retry_timeout: Duration::MAX, backoff: BackoffConfig { init_backoff: Duration::from_secs(1), ..BackoffConfig::default() }, ..RetryConfig::default() };
        let (state, transfer) = (build(ClientOptions::new(), RetryConfig::default()).map_err(StateFailure::from)?, build(transfers, resumed).map_err(StateFailure::from)?);
        Ok(Self { state: Some(Arc::new(state)), archives: Some(Arc::new(archives(Arc::new(transfer))?)) })
    }
}

#[derive(derive_more::Debug)]
struct SharedCredentials {
    provider: SharedCredentialsProvider,
    #[debug(skip)]
    held: Mutex<Option<(Option<SystemTime>, Arc<AwsCredential>)>>,
}

impl SharedCredentials {
    fn new(provider: impl ProvideCredentials + 'static) -> Self { Self { provider: SharedCredentialsProvider::new(provider), held: Mutex::default() } }
}

#[async_trait]
impl CredentialProvider for SharedCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        const MARGIN: SignedDuration = SignedDuration::from_mins(5);
        let mut held = self.held.lock().await;
        let lasting = |expiry: SystemTime| Timestamp::try_from(expiry).is_ok_and(|deadline| deadline.duration_since(Timestamp::now()) > MARGIN);
        let (_, credentials) = match held.as_ref() {
            Some(cached) if cached.0.is_none_or(lasting) => cached,
            _ => {
                let issued = self.provider.provide_credentials().await.map_err(ProviderError::sdk(Provider::Aws, "issue credentials")).map_err(unissued)?;
                let key = AwsCredential { key_id: issued.access_key_id().to_owned(), secret_key: issued.secret_access_key().to_owned(), token: issued.session_token().map(str::to_owned) };
                held.insert((issued.expiry(), Arc::new(key)))
            }
        };
        Ok(Arc::clone(credentials))
    }
}

#[derive(Debug)]
struct Issued<Client>(Client);

#[async_trait]
impl CredentialProvider for Issued<google::Client> {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> { self.0.token().await.map(|bearer| Arc::new(GcpCredential { bearer })).map_err(unissued) }
}

#[async_trait]
impl CredentialProvider for Issued<azure::Client> {
    type Credential = AzureCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AzureCredential>> {
        self.0.token("https://storage.azure.com/.default").await.map(|token| Arc::new(AzureCredential::BearerToken(token))).map_err(unissued)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unissued(source: ProviderError) -> object_store::Error { object_store::Error::Generic { store: "account", source: source.into() } }

impl Accounts {
    pub(crate) async fn service_storage(&self, offering: &HostedService) -> Result<Option<Box<dyn Supplier<Bucket>>>, DeploymentError> {
        let accounts = self.scope(offering.terms().credential);
        Ok(match offering {
            HostedService::AwsObjectStorage(spec) =>
                Some(Box::new(ObjectStorage::aws(&accounts.aws(Some(&spec.region), offering).await?, Location { region: Some(spec.region.to_string()), zone: None }))),
            HostedService::DigitaloceanSpaces(spec) => Some(Box::new(ObjectStorage::digitalocean(&spec.region, accounts.access_key(SPACES, offering)?))),
            HostedService::CloudflareR2 {} => {
                let (endpoint, key) = accounts.r2(R2_BUCKETS, offering)?;
                Some(Box::new(cloudflare::Buckets::at(accounts.cloudflare(offering)?, endpoint, key).await?))
            }
            HostedService::AwsRds(_) | HostedService::AzurePostgres(_) | HostedService::GoogleCloudSql(_) | HostedService::DigitaloceanPostgres(_) => None,
        })
    }

    pub(crate) async fn open(&self, store: &Store) -> Result<Opened, DeploymentError> { self.open_as(store, store.credential_scope()).await }

    pub(crate) async fn open_as(&self, store: &Store, credential: Option<&VariableName>) -> Result<Opened, DeploymentError> {
        let accounts = self.scope(credential);
        let name = store.name();
        let opened = match store {
            Store::Aws(spec) => {
                let region = match &spec.region {
                    Some(region) => Cow::Borrowed(region.as_ref()),
                    None => Cow::Owned(accounts.region_of(name, store).await?),
                };
                let config = accounts.aws(Some(&region), store).await?;
                let provider = config.credentials_provider().ok_or_else(|| AccountError::Unavailable { target: store.to_string(), missing: "AWS credential provider" })?;
                let credentials = accounts.issuing(SharedCredentials::new(provider), AWS, store).await?;
                let domain = match aws::home_region(&region) {
                    "cn-northwest-1" => "amazonaws.com.cn",
                    "eusc-de-east-1" => "amazonaws.eu",
                    _ => "amazonaws.com",
                };
                let endpoint = config.endpoint_url().map_or_else(|| format!("https://s3.{region}.{domain}"), str::to_owned);
                let storage = ObjectStorage::aws(&config, Location { region: Some(region.to_string()), zone: None });
                Opened::bucket(name, storage, &endpoint, &region, credentials)?
            }
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.r2(R2, store)?;
                Opened::bucket(name, ObjectStorage::cloudflare(endpoint, key), endpoint, "auto", Arc::new(SharedCredentials::new(key.credentials())))?
            }
            Store::Compatible(spec) => {
                let (key, endpoint) = (accounts.access_key(credentials::S3, store)?, spec.endpoint.as_ref().as_str());
                let storage = ObjectStorage::compatible(endpoint, &spec.region, key, AddressingStyle::Path);
                Opened::bucket(name, storage, endpoint, &spec.region, Arc::new(SharedCredentials::new(key.credentials())))?
            }
            Store::Backblaze(_) => {
                let storage = backblaze::Buckets::open(accounts.access_key(BACKBLAZE, store)?).await?.storage;
                Opened { state: None, archives: Some(Arc::new(S3 { storage, bucket: name.to_owned() })) }
            }
            Store::Google(_) => {
                let client = accounts.google(store)?;
                let credentials = accounts.issuing(Issued(client.clone()), GOOGLE, store).await?;
                let bucket = GoogleCloudStorageBuilder::new().with_bucket_name(name).with_credentials(credentials);
                Opened::objects(|limits, retries| bucket.clone().with_client_options(limits).with_retry(retries).build(), |archives| Ok(Objects::google(archives, name, client)))?
            }
            Store::Azure(spec) => {
                let client = accounts.azure(store)?;
                let endpoint = client.blob_endpoint(&spec.account);
                let credentials = accounts.issuing(Issued(client.clone()), AZURE, store).await?;
                let container = MicrosoftAzureBuilder::new().with_account(spec.account.as_ref()).with_container_name(name).with_endpoint(endpoint.clone()).with_credentials(credentials);
                Opened::objects(|limits, retries| container.clone().with_client_options(limits).with_retry(retries).build(), |archives| Objects::azure(archives, &endpoint, name, client.credential()))?
            }
            Store::Postgres(spec) => {
                let password = accounts.login(POSTGRES, store, Login::secret)?;
                let options = spec.url.as_ref().as_str().parse::<PgConnectOptions>().map_err(|source| AccountError::Unusable { target: store.to_string(), source: source.into() })?;
                let database = Postgres::open(options.password(password)).await.map_err(StateFailure::from)?;
                Opened { state: Some(Arc::new(database)), archives: None }
            }
        };
        Ok(opened)
    }

    async fn region_of(&self, bucket: &str, store: &Store) -> Result<String, DeploymentError> {
        let config = self.aws(None, store).await?;
        let configured = config.region().map(ToString::to_string).filter(|region| !region.is_empty());
        let is_elsewhere = |region: &String| config.endpoint_url().is_some() || aws::home_region(region) != "us-east-1";
        match configured {
            Some(region) if is_elsewhere(&region) => Ok(region),
            configured => Ok(resolve_bucket_region(bucket, &ClientOptions::new()).await.or_else(|refused| configured.ok_or(refused)).map_err(StateFailure::from)?),
        }
    }

    async fn issuing<C: CredentialProvider>(&self, credentials: C, sets: CredentialSets, store: &Store) -> Result<Arc<C>, AccountError> {
        let refused = |failure| AccountError::Unissued {
            target: store.to_string(),
            credential: Secret::credential(self.prefix.as_ref(), sets),
            source: match failure {
                object_store::Error::Generic { source, .. } => source,
                source => source.into(),
            },
        };
        credentials.get_credential().await.map_err(refused)?;
        Ok(Arc::new(credentials))
    }

    fn r2(&self, sets: CredentialSets, target: impl fmt::Display) -> Result<(&str, AccessKey<'_>), AccountError> {
        self.login(sets, target, |login| match login {
            Login::R2([id, secret, endpoint]) | Login::Buckets([_, id, secret, endpoint]) => Some((endpoint, AccessKey { id, secret, session_token: self.beside(sets) })),
            _ => None,
        })
    }
}
