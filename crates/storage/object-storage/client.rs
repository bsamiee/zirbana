use std::sync::OnceLock;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedHttpClient};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use aws_types::service_config::ServiceConfigKey;
use url::Url;

use crate::capabilities::Capabilities;
use crate::errors::StorageError;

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
    pub(crate) region: Option<String>,
    capabilities: Capabilities,
    #[cfg(feature = "transfers")]
    pub(crate) transfers: std::sync::Arc<tokio::sync::OnceCell<aws_s3_transfer::Client>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl ObjectStorage {
    #[must_use]
    pub fn aws(config: &SdkConfig) -> Self {
        let capabilities = if overrides_endpoint(config) { Capabilities::AWS_ENDPOINT } else { Capabilities::AWS };
        Self::new(Client::new(config), config.region().map(|region| region.as_ref().to_owned()), capabilities)
    }

    pub fn cloudflare(endpoint: &str, key: AccessKey<'_>) -> Result<Self, StorageError> {
        let endpoint = Url::parse(endpoint)
            .ok()
            .filter(is_https_origin)
            .ok_or_else(|| StorageError::Configuration { subject: endpoint.to_owned(), reason: "R2 endpoint must be an HTTPS origin without path, query, fragment or credentials" })?;
        let s3 = connect("auto", endpoint.as_str().trim_end_matches('/').to_owned(), key, AddressingStyle::Path);
        Ok(Self::new(s3, None, Capabilities::CLOUDFLARE))
    }

    pub fn digitalocean(region: &str, key: AccessKey<'_>) -> Result<Self, StorageError> {
        is_dns_label(region).then_some(()).ok_or_else(|| StorageError::Configuration { subject: region.to_owned(), reason: "invalid DigitalOcean Spaces region" })?;
        let s3 = connect(region, format!("https://{region}.digitaloceanspaces.com"), key, AddressingStyle::VirtualHosted);
        Ok(Self::new(s3, Some(region.to_owned()), Capabilities::DIGITALOCEAN))
    }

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
            s3_api_url: Url,
        }
        const AUTHORIZE: &str = "https://api.backblazeb2.com/b2api/v4/b2_authorize_account";
        let request = || crate::errors::Request::new("b2_authorize_account", key.id);
        let failed = |source: zirbana_accounts::ProviderError| StorageError::Rejected { request: request(), status: source.status(), code: None, source: Box::new(source) };
        let http = zirbana_accounts::http::client().map_err(failed)?;
        let authorization: Authorization = zirbana_accounts::http::read(zirbana_accounts::Provider::Backblaze, http.get(AUTHORIZE).basic_auth(key.id, Some(key.secret))).await.map_err(failed)?;
        let endpoint = authorization.api_info.storage_api.s3_api_url;
        let region = endpoint
            .host_str()
            .and_then(|host| host.strip_prefix("s3."))
            .and_then(|host| host.strip_suffix(".backblazeb2.com"))
            .filter(|region| is_https_origin(&endpoint) && endpoint.port().is_none() && is_dns_label(region))
            .ok_or_else(|| StorageError::Configuration { subject: endpoint.to_string(), reason: "Backblaze named an invalid S3 endpoint" })?;
        Ok(Self::new(connect(region, endpoint.to_string(), key, AddressingStyle::Path), Some(region.to_owned()), Capabilities::BACKBLAZE))
    }

    #[must_use]
    pub fn compatible(endpoint: &str, region: &str, key: AccessKey<'_>, addressing: AddressingStyle) -> Self {
        Self::new(connect(region, endpoint.to_owned(), key, addressing), Some(region.to_owned()), Capabilities::COMPATIBLE)
    }

    pub(crate) fn new(s3: Client, region: Option<String>, capabilities: Capabilities) -> Self {
        Self {
            s3,
            region,
            capabilities,
            #[cfg(feature = "transfers")]
            transfers: std::sync::Arc::default(),
        }
    }

    #[must_use]
    pub const fn s3(&self) -> &Client { &self.s3 }

    #[must_use]
    pub const fn capabilities(&self) -> Capabilities { self.capabilities }
}

// --- [CONNECTIONS]

pub(crate) fn http_client() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https()).clone()
}

fn connect(region: &str, endpoint: String, key: AccessKey<'_>, addressing: AddressingStyle) -> Client {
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
    Client::from_conf(config)
}

// --- [ENDPOINTS]

fn overrides_endpoint(config: &SdkConfig) -> bool {
    config.endpoint_url().is_some()
        || (!config.get_origin("endpoint_url").is_client_config()
            && config
                .service_config()
                .and_then(|settings| ServiceConfigKey::builder().service_id("S3").env("AWS_ENDPOINT_URL").profile("endpoint_url").build().ok().and_then(|key| settings.load_config(key)))
                .is_some())
}

fn is_https_origin(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some() && url.username().is_empty() && url.password().is_none() && url.path() == "/" && url.query().is_none() && url.fragment().is_none()
}

fn is_dns_label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 63 && !value.starts_with('-') && !value.ends_with('-') && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}
