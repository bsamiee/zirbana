use core::{error, time::Duration};
#[cfg(any(feature = "aws-sdk", feature = "azure", feature = "google"))]
use std::sync::Arc;

use async_trait::async_trait;
#[cfg(feature = "aws-sdk")]
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
#[cfg(feature = "aws-sdk")]
use jiff::{SignedDuration, Timestamp};
#[cfg(any(feature = "aws-sdk", feature = "azure", feature = "google"))]
use object_store::CredentialProvider;
#[cfg(feature = "aws")]
use object_store::aws::resolve_bucket_region;
#[cfg(feature = "aws-sdk")]
use object_store::aws::{AmazonS3, AmazonS3Builder, AwsCredential};
#[cfg(feature = "azure")]
use object_store::azure::{AzureCredential, MicrosoftAzure, MicrosoftAzureBuilder};
use object_store::client::{HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpService, ReqwestConnector};
#[cfg(feature = "google")]
use object_store::gcp::{GcpCredential, GoogleCloudStorage, GoogleCloudStorageBuilder};
use object_store::{BackoffConfig, ClientOptions, Error, Result, RetryConfig, RetryError};
use reqwest::StatusCode;
#[cfg(feature = "aws-sdk")]
use tokio::sync::Mutex;

#[cfg(feature = "aws-sdk")]
use crate::aws_sdk::AccessKey;
#[cfg(feature = "azure")]
use crate::azure;
use crate::errors::{Answer, ProviderError};
#[cfg(feature = "google")]
use crate::google;
#[cfg(any(feature = "aws-sdk", feature = "azure", feature = "google"))]
use crate::provider::Provider;
#[cfg(feature = "aws")]
use crate::{aws, supplier::Scope};

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(feature = "azure")]
const AZURE_SCOPE: &str = "https://storage.azure.com/.default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Interactive,
    Transfer,
}

impl Profile {
    #[must_use]
    pub fn limits(self) -> (ClientOptions, RetryConfig) {
        match self {
            Self::Interactive => (ClientOptions::new(), RetryConfig::default()),
            Self::Transfer => {
                let backoff = BackoffConfig { init_backoff: Duration::from_secs(1), ..BackoffConfig::default() };
                (ClientOptions::new().with_timeout_disabled().with_read_timeout(Duration::from_mins(10)), RetryConfig { retry_timeout: Duration::MAX, backoff, ..RetryConfig::default() })
            }
        }
    }
}

// --- [CREDENTIALS]

#[cfg(feature = "aws-sdk")]
#[derive(derive_more::Debug)]
struct SdkCredentials {
    provider: SharedCredentialsProvider,
    #[debug(skip)]
    issued: Mutex<Option<(Option<Timestamp>, Arc<AwsCredential>)>>,
}

#[cfg(feature = "aws-sdk")]
impl From<SharedCredentialsProvider> for SdkCredentials {
    fn from(provider: SharedCredentialsProvider) -> Self { Self { provider, issued: Mutex::default() } }
}

#[cfg(feature = "aws-sdk")]
impl SdkCredentials {
    async fn issue(&self) -> Result<Arc<AwsCredential>, ProviderError> {
        const MARGIN: SignedDuration = SignedDuration::from_mins(5);
        let mut issued = self.issued.lock().await;
        let lasts = |expiry: Timestamp| expiry.duration_since(Timestamp::now()) > MARGIN;
        let current = issued.as_ref().filter(|(expiry, _)| expiry.is_none_or(lasts)).map(|(_, credential)| Arc::clone(credential));
        match current {
            Some(credential) => Ok(credential),
            None => {
                let renewed = self.provider.provide_credentials().await.map_err(ProviderError::sdk(Provider::Aws, "issue credentials"))?;
                let credential = AwsCredential { key_id: renewed.access_key_id().to_owned(), secret_key: renewed.secret_access_key().to_owned(), token: renewed.session_token().map(str::to_owned) };
                let expiry = renewed.expiry().map(Timestamp::try_from).transpose().map_err(ProviderError::sdk(Provider::Aws, "read when the credentials expire"))?;
                Ok(Arc::clone(&issued.insert((expiry, Arc::new(credential))).1))
            }
        }
    }
}

#[cfg(feature = "aws-sdk")]
#[async_trait]
impl CredentialProvider for SdkCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> Result<Arc<AwsCredential>> { Ok(self.issue().await?) }
}

// --- [CONNECTORS]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BUCKETS]

#[cfg(feature = "aws-sdk")]
impl AccessKey<'_> {
    pub fn object_store(self, endpoint: &str, region: &str, bucket: &str, profile: Profile) -> Result<AmazonS3, ProviderError> {
        s3(Provider::S3Compatible, SharedCredentialsProvider::new(self.credentials()).into(), endpoint, region, bucket, profile)
    }
}

#[cfg(feature = "aws")]
impl aws::Account {
    pub async fn bucket_region(&self, bucket: &str) -> Result<String, ProviderError> {
        let config = self.config();
        let configured = config.region().map(ToString::to_string).filter(|region| !region.is_empty());
        let is_elsewhere = |region: &String| config.endpoint_url().is_some() || aws::home_region(region) != "us-east-1";
        match configured {
            Some(region) if is_elsewhere(&region) => Ok(region),
            configured => {
                let resolved = resolve_bucket_region(bucket, &ClientOptions::new()).await;
                resolved.or_else(|refused| configured.ok_or(refused)).map_err(ProviderError::sdk(Provider::Aws, "find the region of the bucket"))
            }
        }
    }

    pub async fn object_store(&self, bucket: &str, profile: Profile) -> Result<AmazonS3, ProviderError> {
        let region = self.region()?;
        let domain = match aws::home_region(region).as_str() {
            "cn-northwest-1" => "amazonaws.com.cn",
            "eusc-de-east-1" => "amazonaws.eu",
            _ => "amazonaws.com",
        };
        let endpoint = self.config().endpoint_url().map_or_else(|| format!("https://s3.{region}.{domain}"), str::to_owned);
        let credentials = SdkCredentials::from(self.credentials_provider()?);
        credentials.issue().await?;
        s3(Provider::Aws, credentials, &endpoint, region, bucket, profile)
    }
}

#[cfg(feature = "aws-sdk")]
fn s3(provider: Provider, credentials: SdkCredentials, endpoint: &str, region: &str, bucket: &str, profile: Profile) -> Result<AmazonS3, ProviderError> {
    let (options, retries) = profile.limits();
    let builder = AmazonS3Builder::new().with_bucket_name(bucket).with_endpoint(endpoint).with_region(region).with_credentials(Arc::new(credentials));
    let builder = builder.with_client_options(options).with_retry(retries).with_allow_http(true).with_http_connector(RedactingConnector);
    builder.build().map_err(ProviderError::sdk(provider, "open the bucket"))
}

#[cfg(feature = "azure")]
impl azure::Client {
    pub async fn object_store(&self, account: &str, container: &str, profile: Profile) -> Result<MicrosoftAzure, ProviderError> {
        self.token(AZURE_SCOPE).await?;
        let (options, retries) = profile.limits();
        let builder = MicrosoftAzureBuilder::new().with_account(account).with_container_name(container).with_endpoint(self.blob_endpoint(account));
        let builder = builder.with_credentials(Arc::new(self.clone())).with_client_options(options).with_retry(retries);
        builder.build().map_err(ProviderError::sdk(Provider::Azure, "open the container"))
    }
}

#[cfg(feature = "azure")]
#[async_trait]
impl CredentialProvider for azure::Client {
    type Credential = AzureCredential;

    async fn get_credential(&self) -> Result<Arc<AzureCredential>> { Ok(Arc::new(AzureCredential::BearerToken(self.token(AZURE_SCOPE).await?))) }
}

#[cfg(feature = "google")]
impl google::Client {
    pub async fn object_store(&self, bucket: &str, profile: Profile) -> Result<GoogleCloudStorage, ProviderError> {
        self.token().await?;
        let (options, retries) = profile.limits();
        let builder = GoogleCloudStorageBuilder::new().with_bucket_name(bucket).with_credentials(Arc::new(self.clone()));
        builder.with_client_options(options).with_retry(retries).build().map_err(ProviderError::sdk(Provider::Google, "open the bucket"))
    }
}

#[cfg(feature = "google")]
#[async_trait]
impl CredentialProvider for google::Client {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> Result<Arc<GcpCredential>> { Ok(Arc::new(GcpCredential { bearer: self.token().await? })) }
}

impl From<ProviderError> for Error {
    fn from(source: ProviderError) -> Self { Self::Generic { store: "account", source: source.into() } }
}

// --- [ANSWERS]

#[must_use]
pub fn status(error: &Error) -> Option<StatusCode> { Answer::of(error).status }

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
