use core::error::Error;
use std::sync::{Arc, OnceLock};

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider, SharedHttpClient};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_http_client::tls::Provider as TlsProvider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use http::StatusCode;
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, aws_sdk};

use crate::buckets::{backblaze, cloudflare};

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMATIC: &str = "auto";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct AccessKey<'credential> {
    pub id: &'credential str,
    pub secret: &'credential str,
    pub session_token: Option<&'credential str>,
}

impl AccessKey<'_> {
    pub(crate) fn credentials(self) -> Credentials { Credentials::new(self.id, self.secret, self.session_token.map(str::to_owned), None, env!("CARGO_PKG_NAME")) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressingStyle {
    Path,
    VirtualHosted,
}

#[derive(Debug, Clone)]
pub struct ObjectStorage {
    pub(crate) s3: Client,
    pub(crate) provider: Provider,
    pub(crate) location: Location,
    pub(crate) management: Management,
    #[cfg(feature = "transfers")]
    pub(crate) transfers: Arc<tokio::sync::OnceCell<aws_s3_transfer::Client>>,
}

#[derive(Debug, Clone)]
pub(crate) enum Management {
    S3,
    Cloudflare(cloudflare::Account),
    Backblaze(Arc<backblaze::Session>),
}

impl From<Client> for ObjectStorage {
    fn from(s3: Client) -> Self { Self::new(s3, Provider::S3Compatible) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl ObjectStorage {
    fn new(s3: Client, provider: Provider) -> Self {
        let region = s3.config().region().map(ToString::to_string).filter(|region| region != AUTOMATIC);
        Self {
            s3,
            provider,
            location: Location { region, zone: None },
            management: Management::S3,
            #[cfg(feature = "transfers")]
            transfers: Arc::default(),
        }
    }

    #[must_use]
    pub fn aws(config: &SdkConfig, location: Location) -> Self {
        let region = location.region.clone().map(Region::new).or_else(|| config.region().cloned()).unwrap_or(Region::from_static("us-east-1"));
        let storage = Self::new(Client::from_conf(aws_sdk_s3::config::Builder::from(config).region(region).build()), Provider::Aws);
        Self { location, ..storage }
    }

    #[must_use]
    pub fn cloudflare(endpoint: &str, key: AccessKey<'_>) -> Self { Self::of(Provider::Cloudflare, endpoint, AUTOMATIC, key, AddressingStyle::Path) }

    #[must_use]
    pub fn managed_through(self, client: zirbana_accounts::cloudflare::Client, account: String) -> Self {
        Self { management: Management::Cloudflare(cloudflare::Account { client, id: account }), ..self }
    }

    pub async fn backblaze(key: AccessKey<'_>) -> Result<Self, ProviderError> {
        let (session, endpoint, region) = backblaze::Session::open(key).await?;
        Ok(Self { management: Management::Backblaze(Arc::new(session)), ..Self::of(Provider::Backblaze, endpoint.as_str(), &region, key, AddressingStyle::Path) })
    }

    #[must_use]
    pub fn digitalocean(region: &str, key: AccessKey<'_>) -> Self { Self::of(Provider::Digitalocean, &format!("https://{region}.digitaloceanspaces.com"), region, key, AddressingStyle::VirtualHosted) }

    #[must_use]
    pub fn compatible(endpoint: &str, region: &str, key: AccessKey<'_>, addressing: AddressingStyle) -> Self { Self::of(Provider::S3Compatible, endpoint, region, key, addressing) }

    pub(crate) fn of(provider: Provider, endpoint: &str, region: &str, key: AccessKey<'_>, addressing: AddressingStyle) -> Self {
        let config = aws_sdk_s3::config::Builder::from(&compatible(endpoint, region, key).build()).force_path_style(addressing == AddressingStyle::Path);
        Self::new(Client::from_conf(config.build()), provider)
    }

    #[must_use]
    pub const fn s3(&self) -> &Client { &self.s3 }

    pub(crate) fn at(&self, location: &Location) -> Self {
        match &location.region {
            Some(region) if matches!(self.management, Management::S3) && self.s3.config().region().is_some_and(|held| held.as_ref() != region) =>
                Self::new(Client::from_conf(self.s3.config().to_builder().region(Region::new(region.clone())).build()), self.provider),
            _ => self.clone(),
        }
    }

    pub(crate) fn read_error<E>(&self, operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError + use<E>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        aws_sdk::read_error(self.provider, operation)
    }

    pub(crate) fn setting<T, E>(&self, answer: Result<T, SdkError<E>>, absent: &str, operation: &'static str) -> Result<Option<T>, ProviderError>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        match answer {
            Err(error) if has_code(&error, absent) => Ok(None),
            answer => answer.map(Some).map_err(self.read_error(operation)),
        }
    }

    pub(crate) fn write_error<E>(&self, operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError + use<E>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        aws_sdk::write_error(self.provider, operation)
    }

    pub(crate) fn next<Cursor>(&self, operation: &'static str, is_truncated: Option<bool>, cursor: Option<Cursor>) -> Result<Option<Cursor>, ProviderError> {
        match (is_truncated, cursor) {
            (Some(true), None) => Err(ProviderError::sdk(self.provider, operation)("a truncated page names no next page")),
            (Some(true), next) => Ok(next),
            (Some(false) | None, _) => Ok(None),
        }
    }
}

pub(crate) fn compatible(endpoint: &str, region: &str, key: AccessKey<'_>) -> aws_types::sdk_config::Builder {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(TlsProvider::Rustls(CryptoMode::AwsLc)).build_https()).clone())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(SharedCredentialsProvider::new(key.credentials()))
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
}

// --- [FAILURES]

pub(crate) fn has_code<E: ProvideErrorMetadata>(error: &SdkError<E>, expected: &str) -> bool { error.as_service_error().and_then(ProvideErrorMetadata::code) == Some(expected) }

pub(crate) fn is_unsupported(error: &ProviderError) -> bool {
    matches!(error.status(), Some(StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED))
        || matches!(error.refusal(), Some(Refusal::Unsupported(_)))
        || matches!(error, ProviderError::Sdk { code: Some(code), .. } if matches!(code.as_str(), "NotImplemented" | "MethodNotAllowed"))
}
