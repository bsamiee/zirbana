use core::error::Error;
use core::time::Duration;
use std::error::Report;
use std::sync::Arc;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use jiff::{SignedDuration, Timestamp};
use object_store::aws::{AmazonS3Builder, AwsCredential, AwsCredentialProvider, resolve_bucket_region};
use object_store::azure::{AzureCredential, MicrosoftAzureBuilder};
use object_store::client::{HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpService, ReqwestConnector};
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use object_store::{BackoffConfig, ClientOptions, CredentialProvider, ObjectStore, RetryConfig, StaticCredentialProvider};
use sqlx::postgres::PgConnectOptions;
use tokio::sync::Mutex;
use zirbana::hosting::HostedService;
use zirbana::provider::Store;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Location, Provider, ProviderError, Supplier, aws, azure, google};
use zirbana_backup::{Objects, S3};
use zirbana_object_storage::buckets::{Bucket, backblaze, cloudflare};
use zirbana_object_storage::{AddressingStyle, ObjectStorage};
use zirbana_state::{Postgres, StateFailure};

use super::credentials::{self, BACKBLAZE, CredentialSets, R2, R2_SESSION_TOKEN, S3_SESSION_TOKEN, SPACES, Secret};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [STORES] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Opened {
    pub state: Option<Arc<dyn zirbana_state::Store>>,
    pub archives: Option<Arc<dyn zirbana_backup::Store>>,
}

impl Opened {
    fn bucket(name: &str, storage: ObjectStorage, endpoint: &str, region: &str, credentials: AwsCredentialProvider) -> Result<Self, StateFailure> {
        let state = AmazonS3Builder::new().with_bucket_name(name).with_endpoint(endpoint).with_region(region).with_allow_http(true).with_credentials(credentials);
        let state = state.with_http_connector(Unechoed).build()?;
        Ok(Self { state: Some(Arc::new(state)), archives: Some(Arc::new(S3 { storage, bucket: name.to_owned() })) })
    }

    fn objects<S: ObjectStore>(provider: Provider, build: impl Fn(ClientOptions, RetryConfig) -> object_store::Result<S>) -> Result<Self, StateFailure> {
        let transfers = ClientOptions::new().with_timeout_disabled();
        let resumed = RetryConfig { retry_timeout: Duration::MAX, backoff: BackoffConfig { init_backoff: Duration::from_secs(1), ..BackoffConfig::default() }, ..RetryConfig::default() };
        let (state, archives) = (build(ClientOptions::new(), RetryConfig::default())?, build(transfers, resumed)?);
        Ok(Self { state: Some(Arc::new(state)), archives: Some(Arc::new(Objects { store: Arc::new(archives), provider })) })
    }
}

#[derive(Debug)]
struct Unechoed;

impl HttpConnector for Unechoed {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> { ReqwestConnector::default().connect(options).map(|client| HttpClient::new(UnechoedClient(client))) }
}

#[derive(Debug)]
struct UnechoedClient(HttpClient);

#[async_trait]
impl HttpService for UnechoedClient {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let token = request.headers().get("x-amz-security-token").and_then(|token| token.to_str().ok()).map(str::to_owned);
        let answer = self.0.execute(request).await?;
        let Some(token) = token.filter(|_| !answer.status().is_success()) else { return Ok(answer) };
        let (head, body) = answer.into_parts();
        let body = String::from_utf8_lossy(&body.bytes().await?).replace(&token, "…");
        Ok(HttpResponse::from_parts(head, body.into()))
    }
}

// --- [CREDENTIALS] ---------------------------------------------------------------------

#[derive(Debug)]
struct SharedCredentials {
    provider: SharedCredentialsProvider,
    held: Mutex<Option<Credentials>>,
}

#[async_trait]
impl CredentialProvider for SharedCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        const MARGIN: SignedDuration = SignedDuration::from_mins(5);
        let mut held = self.held.lock().await;
        let lasting = held.take().filter(|held| held.expiry().is_none_or(|expiry| Timestamp::try_from(expiry).is_ok_and(|expiry| expiry.duration_since(Timestamp::now()) > MARGIN)));
        let credentials = match lasting {
            Some(credentials) => credentials,
            None => self.provider.provide_credentials().await.map_err(ProviderError::sdk(Provider::Aws, "issue credentials")).map_err(unissued)?,
        };
        let credentials = held.insert(credentials);
        Ok(Arc::new(AwsCredential { key_id: credentials.access_key_id().to_owned(), secret_key: credentials.secret_access_key().to_owned(), token: credentials.session_token().map(str::to_owned) }))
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

fn unissued(source: ProviderError) -> object_store::Error { object_store::Error::Generic { store: "account", source: source.into() } }

fn fixed(AccessKey { id, secret, session_token }: AccessKey<'_>) -> AwsCredentialProvider {
    Arc::new(StaticCredentialProvider::new(AwsCredential { key_id: id.to_owned(), secret_key: secret.to_owned(), token: session_token.map(str::to_owned) }))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn service_storage(&self, offering: &HostedService) -> Result<Option<Box<dyn Supplier<Bucket>>>, DeploymentError> {
        let accounts = self.scope(offering.credential_scope());
        Ok(match offering {
            HostedService::AwsObjectStorage(spec) => Some(Box::new(ObjectStorage::aws(&accounts.aws(&spec.region, offering).await?, Location { region: Some(spec.region.to_string()), zone: None }))),
            HostedService::DigitaloceanSpaces(spec) => {
                let [id, secret] = accounts.keys(SPACES, offering)?;
                Some(Box::new(ObjectStorage::digitalocean(&spec.region, AccessKey { id, secret, session_token: None })))
            }
            HostedService::CloudflareR2 {} => {
                let (endpoint, key) = accounts.r2(offering)?;
                Some(Box::new(cloudflare::Buckets::at(accounts.cloudflare(offering)?, endpoint, key).await?))
            }
            HostedService::AwsRds(_) | HostedService::AzurePostgres(_) | HostedService::GoogleCloudSql(_) | HostedService::DigitaloceanPostgres(_) | HostedService::DopplerProject {} => None,
        })
    }

    pub(crate) async fn open(&self, store: &Store) -> Result<Opened, DeploymentError> {
        let accounts = self.scope(store.credential_scope());
        let name = store.name();
        let opened = match store {
            Store::Aws(spec) => {
                let region = match &spec.region {
                    Some(region) => region.to_string(),
                    None => accounts.region_of(name, store).await?,
                };
                let config = accounts.aws(&region, store).await?;
                let provider = config.credentials_provider().ok_or_else(|| accounts.missing(credentials::AWS, store))?;
                let credentials = accounts.issuing(SharedCredentials { provider, held: Mutex::default() }, credentials::AWS, store).await?;
                let domain = match aws::home_region(&region) {
                    "cn-northwest-1" => "amazonaws.com.cn",
                    "eusc-de-east-1" => "amazonaws.eu",
                    _ => "amazonaws.com",
                };
                let endpoint = config.endpoint_url().map_or_else(|| format!("https://s3.{region}.{domain}"), str::to_owned);
                let storage = ObjectStorage::aws(&config, Location { region: Some(region.clone()), zone: None });
                Opened::bucket(name, storage, &endpoint, &region, credentials)?
            }
            Store::Cloudflare(_) => {
                let (endpoint, key) = accounts.r2(store)?;
                Opened::bucket(name, ObjectStorage::cloudflare(endpoint, key), endpoint, "auto", fixed(key))?
            }
            Store::Compatible(spec) => {
                let [id, secret] = accounts.keys(credentials::S3, store)?;
                let (key, endpoint) = (AccessKey { id, secret, session_token: accounts.value(S3_SESSION_TOKEN) }, spec.endpoint.as_ref().as_str());
                Opened::bucket(name, ObjectStorage::compatible(endpoint, &spec.region, key, AddressingStyle::Path), endpoint, &spec.region, fixed(key))?
            }
            Store::Backblaze(_) => {
                let [id, secret] = accounts.keys(BACKBLAZE, store)?;
                let storage = backblaze::Buckets::open(AccessKey { id, secret, session_token: None }).await?.storage;
                Opened { state: None, archives: Some(Arc::new(S3 { storage, bucket: name.to_owned() })) }
            }
            Store::Google(_) => {
                let credentials = accounts.issuing(Issued(accounts.google(store)?), credentials::GOOGLE, store).await?;
                let bucket = GoogleCloudStorageBuilder::new().with_bucket_name(name).with_credentials(credentials);
                Opened::objects(Provider::Google, |limits, retries| bucket.clone().with_client_options(limits).with_retry(retries).build())?
            }
            Store::Azure(spec) => {
                let client = accounts.azure(store)?;
                let endpoint = client.blob_endpoint(&spec.account);
                let credentials = accounts.issuing(Issued(client), credentials::AZURE, store).await?;
                let container = MicrosoftAzureBuilder::new().with_account(spec.account.as_ref()).with_container_name(name).with_endpoint(endpoint).with_credentials(credentials);
                Opened::objects(Provider::Azure, |limits, retries| container.clone().with_client_options(limits).with_retry(retries).build())?
            }
            Store::Postgres(spec) => {
                let password = accounts.token(credentials::POSTGRES, store)?;
                let options = spec.url.as_ref().as_str().parse::<PgConnectOptions>().map_err(|source| AccountError::Unusable { target: store.to_string(), source: source.into() })?;
                let database = Postgres::open(options.password(password)).await.map_err(StateFailure::from)?;
                Opened { state: Some(Arc::new(database)), archives: None }
            }
        };
        Ok(opened)
    }

    async fn region_of(&self, bucket: &str, store: &Store) -> Result<String, DeploymentError> {
        let config = self.aws_in(None, store).await?;
        let configured = config.region().map(ToString::to_string).filter(|region| !region.is_empty());
        let is_elsewhere = |region: &String| config.endpoint_url().is_some() || aws::home_region(region) != "us-east-1";
        match configured {
            Some(region) if is_elsewhere(&region) => Ok(region),
            configured => Ok(resolve_bucket_region(bucket, &ClientOptions::new()).await.or_else(|refused| configured.ok_or(refused)).map_err(StateFailure::from)?),
        }
    }

    async fn issuing<C: CredentialProvider>(&self, credentials: C, sets: CredentialSets, store: &Store) -> Result<Arc<C>, AccountError> {
        let refused = |source: object_store::Error| {
            let reason = source.source().map_or_else(|| source.to_string(), |cause| Report::new(cause).to_string());
            AccountError::Unissued { target: store.to_string(), credential: Secret::credential(self.prefix(), sets), reason }
        };
        credentials.get_credential().await.map_err(refused)?;
        Ok(Arc::new(credentials))
    }

    fn r2(&self, target: impl core::fmt::Display) -> Result<(&str, AccessKey<'_>), AccountError> {
        let [id, secret, endpoint] = self.keys(R2, target)?;
        Ok((endpoint, AccessKey { id, secret, session_token: self.value(R2_SESSION_TOKEN) }))
    }
}
