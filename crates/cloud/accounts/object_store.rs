use core::{error, time::Duration};
use std::sync::Arc;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_types::SdkConfig;
use jiff::Timestamp;
use object_store::aws::{AmazonS3Builder, AwsCredential};
use object_store::client::{HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpService, ReqwestConnector};
use object_store::{BackoffConfig, ClientOptions, CredentialProvider, Error, ObjectStore, Result, RetryConfig, RetryError};
use reqwest::StatusCode;

use crate::aws_sdk::{self, AccessKey};
use crate::errors::{Answer, ProviderError, Refusal};
use crate::http::Cache;
use crate::provider::{Login, Provider};

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(feature = "azure")]
const STORAGE_SCOPE: &str = "https://storage.azure.com/.default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Bucket {
    pub name: String,
    pub provider: Provider,
    pub endpoint: String,
    pub service: Service,
    pub login: Result<Login, Refusal>,
}

impl Bucket {
    pub fn s3(provider: Provider, endpoint: &str, region: &str, key: AccessKey<'_>, name: &str) -> Self {
        let service = Service::S3 { region: region.to_owned(), config: key.config(endpoint, region).build().into() };
        Self { name: name.to_owned(), provider, endpoint: endpoint.to_owned(), service, login: key.login() }
    }

    pub async fn sign_in(&self) -> Result<(), ProviderError> {
        match &self.service {
            Service::S3 { config, .. } => aws_sdk::credentials(self.provider, config).await.map(drop),
            #[cfg(feature = "azure")]
            Service::Azure { client, .. } => client.token(STORAGE_SCOPE).await.map(drop),
            #[cfg(feature = "google")]
            Service::Google(client) => client.token().await.map(drop),
        }
    }

    pub fn object_store(&self, silence: Option<Duration>) -> Result<Arc<dyn ObjectStore>, ProviderError> {
        let unopened = ProviderError::sdk(self.provider, "open the bucket");
        let backoff = BackoffConfig { init_backoff: Duration::from_secs(1), ..BackoffConfig::default() };
        let (options, retries) = silence
            .map_or_default(|silence| (ClientOptions::new().with_timeout_disabled().with_read_timeout(silence), RetryConfig { retry_timeout: Duration::MAX, backoff, ..RetryConfig::default() }));
        Ok(match &self.service {
            Service::S3 { region, config } => {
                let credentials = SdkCredentials { provider: self.provider, config: SdkConfig::clone(config), issued: Cache::default() };
                let builder = AmazonS3Builder::new().with_bucket_name(&self.name).with_endpoint(&self.endpoint).with_region(region).with_credentials(Arc::new(credentials));
                let builder = builder.with_client_options(options).with_retry(retries).with_allow_http(true).with_http_connector(RedactingConnector);
                Arc::new(builder.build().map_err(unopened)?)
            }
            #[cfg(feature = "azure")]
            Service::Azure { account, client } => {
                let builder = object_store::azure::MicrosoftAzureBuilder::new().with_account(account).with_container_name(&self.name).with_endpoint(self.endpoint.clone());
                let builder = builder.with_credentials(Arc::new(crate::azure::Client::clone(client))).with_client_options(options).with_retry(retries);
                Arc::new(builder.build().map_err(unopened)?)
            }
            #[cfg(feature = "google")]
            Service::Google(client) => {
                let builder = object_store::gcp::GoogleCloudStorageBuilder::new().with_bucket_name(&self.name).with_credentials(Arc::new(client.clone()));
                Arc::new(builder.with_client_options(options).with_retry(retries).build().map_err(unopened)?)
            }
        })
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Service {
    S3 {
        region: String,
        config: Box<SdkConfig>,
    },
    #[cfg(feature = "azure")]
    Azure {
        account: String,
        client: Box<crate::azure::Client>,
    },
    #[cfg(feature = "google")]
    Google(crate::google::Client),
}

// --- [TRANSPORT]

#[derive(Debug, Clone, Copy)]
pub struct RedactingConnector;

impl HttpConnector for RedactingConnector {
    fn connect(&self, options: &ClientOptions) -> Result<HttpClient> { ReqwestConnector::default().connect(options).map(|client| HttpClient::new(Redacting(client))) }
}

#[derive(Debug)]
struct Redacting(HttpClient);

#[async_trait]
impl HttpService for Redacting {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let token = request.headers().get("x-amz-security-token").and_then(|token| token.to_str().ok()).map(str::to_owned);
        let answer = self.0.execute(request).await?;
        let Some(token) = token.filter(|_| !answer.status().is_success()) else { return Ok(answer) };
        let (head, body) = answer.into_parts();
        let body = String::from_utf8_lossy(&body.bytes().await?).replace(&token, "…");
        Ok(HttpResponse::from_parts(head, body.into()))
    }
}

// --- [CREDENTIALS]

#[derive(Debug)]
struct SdkCredentials {
    provider: Provider,
    config: SdkConfig,
    issued: Cache,
}

#[async_trait]
impl CredentialProvider for SdkCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> Result<Arc<AwsCredential>> {
        let lasts = |held: &Credentials| held.expiry().is_none_or(|expiry| Timestamp::try_from(expiry).is_ok_and(|expiry| expiry > Timestamp::now() + Duration::from_mins(5)));
        let held = self.issued.renewed("credentials", lasts, async || aws_sdk::credentials(self.provider, &self.config).await).await?;
        Ok(Arc::new(AwsCredential { key_id: held.access_key_id().to_owned(), secret_key: held.secret_access_key().to_owned(), token: held.session_token().map(str::to_owned) }))
    }
}

#[cfg(feature = "azure")]
#[async_trait]
impl CredentialProvider for crate::azure::Client {
    type Credential = object_store::azure::AzureCredential;

    async fn get_credential(&self) -> Result<Arc<Self::Credential>> { Ok(Arc::new(object_store::azure::AzureCredential::BearerToken(self.token(STORAGE_SCOPE).await?))) }
}

#[cfg(feature = "google")]
#[async_trait]
impl CredentialProvider for crate::google::Client {
    type Credential = object_store::gcp::GcpCredential;

    async fn get_credential(&self) -> Result<Arc<Self::Credential>> { Ok(Arc::new(object_store::gcp::GcpCredential { bearer: self.token().await? })) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ERRORS]

impl From<ProviderError> for Error {
    fn from(source: ProviderError) -> Self { Self::Generic { store: "account", source: source.into() } }
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let status = match cause.downcast_ref() {
        Some(Error::NotFound { .. }) => Some(StatusCode::NOT_FOUND),
        Some(Error::PermissionDenied { .. }) => Some(StatusCode::FORBIDDEN),
        Some(Error::Unauthenticated { .. }) => Some(StatusCode::UNAUTHORIZED),
        Some(Error::AlreadyExists { .. }) => Some(StatusCode::CONFLICT),
        Some(Error::Precondition { .. }) => Some(StatusCode::PRECONDITION_FAILED),
        _ => cause.downcast_ref().and_then(RetryError::status),
    };
    status.map(|_| Answer { status, .. })
}

// --- [ACCOUNTS]

#[cfg(feature = "aws")]
impl crate::aws::Account {
    pub async fn bucket(&self, name: &str) -> Result<Bucket, ProviderError> {
        let region = match crate::Scope::location(self).region.clone() {
            Some(region) => region,
            None => self.bucket_region(name).await?,
        };
        let config = self.at(&crate::Location { region: Some(region.clone()), zone: None });
        let endpoint = match config.endpoint_url() {
            Some(endpoint) => endpoint.to_owned(),
            None => format!("https://s3.{}", crate::aws::regional_domain(&region)?),
        };
        Ok(Bucket { name: name.to_owned(), provider: Provider::Aws, endpoint, service: Service::S3 { region, config: config.into() }, login: self.login.clone() })
    }

    async fn bucket_region(&self, bucket: &str) -> Result<String, ProviderError> {
        let config = self.config();
        let configured = config.region().map(ToString::to_string).filter(|region| !region.is_empty());
        let is_elsewhere = |region: &String| config.endpoint_url().is_some() || crate::aws::home_region(region) != "us-east-1";
        match configured {
            Some(region) if is_elsewhere(&region) => Ok(region),
            configured => {
                let resolved = object_store::aws::resolve_bucket_region(bucket, &ClientOptions::new()).await;
                resolved.or_else(|refused| configured.ok_or(refused)).map_err(ProviderError::sdk(Provider::Aws, "find the region of the bucket"))
            }
        }
    }
}

#[cfg(feature = "azure")]
impl crate::azure::Client {
    pub fn bucket(&self, account: &str, container: &str) -> Bucket {
        let service = Service::Azure { account: account.to_owned(), client: Box::new(self.clone()) };
        Bucket { name: container.to_owned(), provider: Provider::Azure, endpoint: self.blob_endpoint(account), service, login: self.login.clone() }
    }
}

#[cfg(feature = "google")]
impl crate::google::Client {
    pub fn bucket(&self, name: &str) -> Bucket {
        Bucket { name: name.to_owned(), provider: Provider::Google, endpoint: "https://storage.googleapis.com".to_owned(), service: Service::Google(self.clone()), login: self.login.clone() }
    }
}
