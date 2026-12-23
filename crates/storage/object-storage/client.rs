use std::sync::OnceLock;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedHttpClient};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;

#[cfg(feature = "backblaze")]
use crate::errors::StorageError;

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
    #[cfg(feature = "transfers")]
    pub(crate) transfers: std::sync::Arc<tokio::sync::OnceCell<aws_s3_transfer::Client>>,
}

impl From<Client> for ObjectStorage {
    fn from(s3: Client) -> Self {
        Self {
            s3,
            #[cfg(feature = "transfers")]
            transfers: std::sync::Arc::default(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl ObjectStorage {
    #[must_use]
    pub fn aws(config: &SdkConfig) -> Self { Client::new(config).into() }

    #[must_use]
    pub fn cloudflare(endpoint: &str, key: AccessKey<'_>) -> Self { Self::compatible(endpoint, AUTOMATIC, key, AddressingStyle::Path) }

    #[must_use]
    pub fn digitalocean(region: &str, key: AccessKey<'_>) -> Self { Self::compatible(&format!("https://{region}.digitaloceanspaces.com"), region, key, AddressingStyle::VirtualHosted) }

    #[cfg(feature = "backblaze")]
    pub async fn backblaze(key: AccessKey<'_>) -> Result<Self, StorageError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Authorization {
            api_info: ApiInfo,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ApiInfo {
            storage_api: StorageApi,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StorageApi {
            s3_api_url: url::Url,
        }
        const AUTHORIZE: &str = "https://api.backblazeb2.com/b2api/v4/b2_authorize_account";
        let request = || crate::errors::Request::new("b2_authorize_account", key.id);
        let failed = |source: zirbana_accounts::ProviderError| StorageError::Rejected { request: request(), status: source.status(), code: None, source: Box::new(source) };
        let http = zirbana_accounts::http::client().map_err(failed)?;
        let authorization: Authorization = zirbana_accounts::http::read(zirbana_accounts::Provider::Backblaze, http.get(AUTHORIZE).basic_auth(key.id, Some(key.secret))).await.map_err(failed)?;
        let endpoint = authorization.api_info.storage_api.s3_api_url;
        let region =
            endpoint.host_str().and_then(|host| host.split('.').nth(1)).ok_or_else(|| StorageError::unreadable("b2_authorize_account", key.id, format!("the endpoint {endpoint} names no region")))?;
        Ok(Self::compatible(endpoint.as_str(), region, key, AddressingStyle::Path))
    }

    #[must_use]
    pub fn compatible(endpoint: &str, region: &str, key: AccessKey<'_>, addressing: AddressingStyle) -> Self {
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(http_client())
            .endpoint_url(endpoint)
            .region(Region::new(region.to_owned()))
            .credentials_provider(key.credentials())
            .force_path_style(addressing == AddressingStyle::Path)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .build();
        Client::from_conf(config).into()
    }

    #[must_use]
    pub const fn s3(&self) -> &Client { &self.s3 }

    pub(crate) fn region(&self) -> Option<&str> { self.s3.config().region().map(AsRef::as_ref).filter(|region| *region != AUTOMATIC) }
}

pub(crate) fn http_client() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https()).clone()
}
