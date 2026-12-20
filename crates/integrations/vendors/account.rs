use std::collections::BTreeMap;
use std::env;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use aws_config::BehaviorVersion;
use aws_sdk_ec2::config::{Credentials, Region};
use aws_types::SdkConfig;
use azure_core::credentials::{Secret, TokenCredential};
use azure_identity::{ClientSecretCredential, DeveloperToolsCredential, ManagedIdentityCredential, WorkloadIdentityCredential};
use google_cloud_auth::credentials::{self, external_account, service_account};
use reqwest::{Certificate, Identity};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use zirbana_document::machine::Capacity;
use zirbana_document::names::VariableName;
use zirbana_document::provider::{aws, azure, google, incus};
use zirbana_document::secret::credential_variable;
use zirbana_document::wire::read;

use crate::azure::ResourceManager;
use crate::compute::incus::Client;
use crate::error::{VendorsError, sdk};
use crate::google::Session;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    #[display("DigitalOcean")]
    Digitalocean,
    #[display("AWS")]
    Aws,
    #[display("Azure")]
    Azure,
    Backblaze,
    #[display("Google Cloud")]
    Google,
    Cloudflare,
    Hostinger,
    Incus,
    #[display("S3-compatible storage")]
    S3Compatible,
    Tailscale,
    #[display("NetBird")]
    Netbird,
}

impl Provider {
    #[must_use]
    pub const fn for_capacity(capacity: &Capacity) -> Option<Self> {
        match capacity {
            Capacity::Ssh(_) => None,
            Capacity::Aws(_) => Some(Self::Aws),
            Capacity::Azure(_) => Some(Self::Azure),
            Capacity::Google(_) => Some(Self::Google),
            Capacity::Digitalocean(_) => Some(Self::Digitalocean),
            Capacity::Hostinger(_) => Some(Self::Hostinger),
            Capacity::Incus(_) => Some(Self::Incus),
        }
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Accounts {
    names: Arc<BTreeMap<String, SecretString>>,
    native: bool,
    prefix: Option<VariableName>,
    selected: Arc<Sdks>,
    scopes: Arc<Mutex<BTreeMap<Option<VariableName>, Arc<Sdks>>>>,
}

#[derive(Debug, Default)]
struct Sdks {
    aws: Mutex<BTreeMap<Option<String>, Arc<OnceCell<SdkConfig>>>>,
    google: OnceCell<Arc<Session>>,
    incus: Mutex<BTreeMap<(String, String), Arc<OnceLock<Client>>>>,
    digitalocean: OnceLock<crate::digitalocean::Api>,
    hostinger: OnceLock<crate::compute::hostinger::VpsClient>,
    backblaze: OnceCell<(String, reqwest::Url)>,
    azure: OnceCell<ResourceManager>,
    tailscale: OnceLock<Arc<crate::network::overlay::OAuth>>,
}

impl Accounts {
    #[must_use]
    pub fn new(names: &BTreeMap<String, SecretString>, native: bool) -> Self {
        let selected = Arc::default();
        let scopes = Arc::new(Mutex::new([(None, Arc::clone(&selected))].into()));
        Self { names: Arc::new(names.clone()), native, prefix: None, selected, scopes }
    }

    #[must_use]
    pub fn scope(&self, prefix: Option<&VariableName>) -> Self {
        if self.prefix.as_ref() == prefix {
            self.clone()
        } else {
            let prefix = prefix.cloned();
            let selected = Arc::clone(self.scopes.lock().unwrap_or_else(PoisonError::into_inner).entry(prefix.clone()).or_default());
            Self { prefix, selected, ..self.clone() }
        }
    }

    #[must_use]
    pub const fn prefix(&self) -> Option<&VariableName> { self.prefix.as_ref() }

    pub(super) fn value(&self, name: &str) -> Option<&str> { self.names.get(credential_variable(self.prefix(), name).as_ref()).map(SecretString::expose_secret).filter(|value| !value.is_empty()) }

    pub(super) fn missing_credential(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> VendorsError {
        VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::secret::Secret::credential(self.prefix(), alternatives) }
    }

    pub(super) fn select(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<Vec<&str>, VendorsError> {
        let selected = alternatives.iter().find_map(|set| set.iter().map(|name| self.value(name)).collect());
        selected.ok_or_else(|| self.missing_credential(alternatives, target))
    }

    pub(crate) fn keys<const N: usize>(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<[&str; N], VendorsError> {
        alternatives
            .iter()
            .filter_map(|names| <&[&str; N]>::try_from(*names).ok())
            .find_map(|names| names.each_ref().map(|name| self.value(name)).into_iter().collect::<Option<Vec<_>>>()?.try_into().ok())
            .ok_or_else(|| self.missing_credential(alternatives, target))
    }

    pub fn token(&self, options: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<&str, VendorsError> { self.keys(options, target).map(|[token]| token) }

    pub(crate) fn digitalocean(&self, target: impl core::fmt::Display) -> Result<crate::digitalocean::Api, VendorsError> {
        self.selected.digitalocean.get_or_try_init(|| crate::digitalocean::Api::new(self.token(zirbana_document::provider::digitalocean::CREDENTIAL, target)?)).cloned()
    }

    pub(crate) fn hostinger(&self, target: impl core::fmt::Display) -> Result<crate::compute::hostinger::VpsClient, VendorsError> {
        self.selected.hostinger.get_or_try_init(|| crate::compute::hostinger::VpsClient::connect(self.token(zirbana_document::provider::hostinger::CREDENTIAL, target)?)).cloned()
    }

    pub(crate) fn tailscale(&self, client_id: &str, secret: &str) -> Arc<crate::network::overlay::OAuth> {
        Arc::clone(self.selected.tailscale.get_or_init(|| Arc::new(crate::network::overlay::OAuth::new(client_id, secret))))
    }

    pub async fn aws(&self, region: &str, target: impl core::fmt::Display) -> Result<SdkConfig, VendorsError> { self.aws_in(Some(region), target).await }

    pub(super) async fn aws_in(&self, region: Option<&str>, target: impl core::fmt::Display) -> Result<SdkConfig, VendorsError> {
        let slot = Arc::clone(self.selected.aws.lock().unwrap_or_else(PoisonError::into_inner).entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let builder = aws_config::defaults(BehaviorVersion::latest()).http_client(crate::http::aws_client());
            let builder = match region {
                Some(region) => builder.region(Region::new(region.to_owned())),
                None => builder,
            };
            let configured = aws::CREDENTIAL.iter().copied().flatten().any(|key| self.value(key).is_some());
            let builder = match (self.native(), configured) {
                (true, false) => builder,
                _ => {
                    let [id, secret] = self.keys(aws::CREDENTIAL, target)?;
                    builder.credentials_provider(Credentials::new(id, secret, self.value(aws::SESSION_TOKEN).map(str::to_owned), None, "configured"))
                }
            };
            Ok::<_, VendorsError>(builder.load().await)
        })
        .await
        .cloned()
    }

    pub(crate) async fn google(&self, target: impl core::fmt::Display) -> Result<Arc<Session>, VendorsError> {
        const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
        let decode = |json: &str| read(json.as_bytes()).map_err(sdk(Provider::Google, "decode credential"));
        let credential = self
            .selected
            .google
            .get_or_try_init(async || {
                let result = match (self.value(google::SERVICE_ACCOUNT), self.value(google::EXTERNAL_ACCOUNT)) {
                    (Some(json), _) => service_account::Builder::new(decode(json)?).with_access_specifier(service_account::AccessSpecifier::from_scopes([SCOPE])).build(),
                    (_, Some(json)) => external_account::Builder::new(decode(json)?).with_scopes([SCOPE]).build(),
                    _ if self.native() => credentials::Builder::default().with_scopes([SCOPE]).build(),
                    _ => return Err(self.missing_credential(google::CREDENTIAL, target)),
                };
                result.map(|credential| Arc::new(Session::new(credential))).map_err(sdk(Provider::Google, "build credential"))
            })
            .await?;
        Ok(credential.clone())
    }

    pub(crate) async fn azure(&self, target: impl core::fmt::Display) -> Result<&ResourceManager, VendorsError> {
        self.selected
            .azure
            .get_or_try_init(async || {
                let [tenant, id, secret] = [azure::TENANT, azure::CLIENT, azure::SECRET].map(|name| self.value(name));
                let configured = [tenant, id, secret].into_iter().any(|value| value.is_some());
                let client: Arc<dyn TokenCredential> = match (self.value(azure::TOKEN), tenant, id, secret) {
                    (Some(token), _, _, _) => return ResourceManager::bearer(token),
                    (None, Some(tenant), Some(id), Some(secret)) =>
                        ClientSecretCredential::new(tenant, id.to_owned(), Secret::new(secret.to_owned()), None).map_err(sdk(Provider::Azure, "build client credential"))?,
                    _ if configured || !self.native() => return Err(self.missing_credential(azure::CREDENTIAL, target)),
                    _ if env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some() => WorkloadIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use workload identity"))?,
                    _ if ["IDENTITY_ENDPOINT", "MSI_ENDPOINT"].into_iter().any(|name| env::var_os(name).is_some())
                        || env::var("AZURE_TOKEN_CREDENTIALS").is_ok_and(|value| value.eq_ignore_ascii_case("ManagedIdentityCredential")) =>
                        ManagedIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use managed identity"))?,
                    _ => DeveloperToolsCredential::new(None).map_err(sdk(Provider::Azure, "use Azure developer credentials"))?,
                };
                ResourceManager::authenticated(client)
            })
            .await
    }

    pub(crate) fn incus(&self, spec: &incus::Machine) -> Result<Client, VendorsError> {
        let endpoint = match &spec.endpoint {
            incus::Endpoint::Unix(socket) => format!("unix:{}", socket.display()),
            incus::Endpoint::Https(url) => url.to_string(),
        };
        let slot = Arc::clone(self.selected.incus.lock().unwrap_or_else(PoisonError::into_inner).entry((endpoint, spec.project.clone())).or_default());
        slot.get_or_try_init(|| match &spec.endpoint {
            incus::Endpoint::Unix(socket) => Client::unix(socket, &spec.project),
            incus::Endpoint::Https(url) => {
                let identity = self.token(incus::CREDENTIAL, url)?;
                let identity = Identity::from_pem(identity.as_bytes()).map_err(sdk(Provider::Incus, "decode the Incus client identity"))?;
                let roots = self.value(incus::SERVER_CA).map(|pem| Certificate::from_pem_bundle(pem.as_bytes()).map_err(sdk(Provider::Incus, "decode the Incus server CA"))).transpose()?;
                let client = crate::http::builder().https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(VendorsError::Client)?;
                Client::new(client, url.clone(), &spec.project)
            }
        })
        .cloned()
    }

    pub(crate) async fn backblaze(&self, id: &str, secret: &str) -> Result<&(String, reqwest::Url), VendorsError> {
        self.selected.backblaze.get_or_try_init(|| crate::objects::backblaze_endpoint(id, secret)).await
    }

    const fn native(&self) -> bool { self.native && self.prefix.is_none() }
}
