use std::collections::BTreeMap;
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use aws_config::BehaviorVersion;
use aws_sdk_ec2::config::{Credentials, Region};
use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use azure_core::credentials::{Secret, TokenCredential};
use azure_identity::{ClientSecretCredential, DeveloperToolsCredential, ManagedIdentityCredential, WorkloadIdentityCredential};
use google_cloud_auth::credentials::{self, external_account, service_account};
use reqwest::redirect::Policy;
use reqwest::{Certificate, Client, Identity};
use serde::{Deserialize, Serialize};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
use zirbana_document::machine::Capacity;
use zirbana_document::names::VariableName;
use zirbana_document::provider::{aws, azure, google, incus};
use zirbana_document::secret::credential_variable;
use zirbana_document::wire::read;

use crate::azure::ResourceManager;
use crate::compute::incus::IncusClient;
use crate::error::{VendorsError, sdk};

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
pub struct Accounts<'secrets> {
    names: &'secrets BTreeMap<String, SecretString>,
    native: bool,
    prefix: Option<VariableName>,
    selected: Arc<Sdks>,
    scopes: Arc<Mutex<BTreeMap<Option<VariableName>, Arc<Sdks>>>>,
}

#[derive(Debug, Default)]
struct Sdks {
    aws: Mutex<BTreeMap<Option<String>, Arc<OnceCell<SdkConfig>>>>,
    google: OnceCell<credentials::Credentials>,
    azure: OnceCell<ResourceManager>,
}

impl<'secrets> Accounts<'secrets> {
    #[must_use]
    pub fn new(names: &'secrets BTreeMap<String, SecretString>, native: bool) -> Self {
        let selected = Arc::default();
        let scopes = Arc::new(Mutex::new([(None, Arc::clone(&selected))].into()));
        Self { names, native, prefix: None, selected, scopes }
    }

    #[must_use]
    pub fn scope(&self, prefix: Option<&VariableName>) -> Self {
        match self.prefix.as_ref() == prefix {
            true => self.clone(),
            false => {
                let prefix = prefix.cloned();
                let selected = Arc::clone(self.scopes.lock().unwrap_or_else(PoisonError::into_inner).entry(prefix.clone()).or_default());
                Self { prefix, selected, ..self.clone() }
            }
        }
    }

    #[must_use]
    pub fn prefix(&self) -> Option<&VariableName> { self.prefix.as_ref() }

    pub(super) fn value(&self, name: &str) -> Option<&'secrets str> {
        self.names.get(credential_variable(self.prefix(), name).as_ref()).map(SecretString::expose_secret).filter(|value| !value.is_empty())
    }

    pub(super) fn missing_credential(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> VendorsError {
        VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::secret::Secret::credential(self.prefix(), alternatives) }
    }

    pub(super) fn select(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<Vec<&'secrets str>, VendorsError> {
        let selected = alternatives.iter().find_map(|set| set.iter().map(|name| self.value(name)).collect());
        selected.ok_or_else(|| self.missing_credential(alternatives, target))
    }

    pub(crate) fn keys<const N: usize>(
        &self,
        alternatives: &'static [&'static [&'static str]],
        target: impl core::fmt::Display,
    ) -> Result<[&'secrets str; N], VendorsError> {
        alternatives.iter()
            .filter_map(|names| <&[&str; N]>::try_from(*names).ok())
            .find_map(|names| names.each_ref().map(|name| self.value(name)).into_iter().collect::<Option<Vec<_>>>()?.try_into().ok())
            .ok_or_else(|| self.missing_credential(alternatives, target))
    }

    pub fn token(&self, options: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<&'secrets str, VendorsError> {
        self.keys(options, target).map(|[token]| token)
    }

    pub fn digitalocean(&self, target: impl core::fmt::Display) -> Result<rsdo::Client, VendorsError> {
        crate::digitalocean::account(self.token(zirbana_document::provider::digitalocean::CREDENTIAL, target)?)
    }

    pub fn hostinger(&self, target: impl core::fmt::Display) -> Result<crate::compute::hostinger::VpsClient, VendorsError> {
        crate::compute::hostinger::VpsClient::connect(self.token(zirbana_document::provider::hostinger::CREDENTIAL, target)?)
    }

    pub async fn aws(&self, region: &str, target: impl core::fmt::Display) -> Result<SdkConfig, VendorsError> { self.aws_in(Some(region), target).await }

    pub(super) async fn aws_in(&self, region: Option<&str>, target: impl core::fmt::Display) -> Result<SdkConfig, VendorsError> {
        let slot = Arc::clone(self.selected.aws.lock().unwrap_or_else(PoisonError::into_inner).entry(region.map(str::to_owned)).or_default());
        slot.get_or_try_init(async || {
            let http = aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https();
            let builder = aws_config::defaults(BehaviorVersion::latest()).http_client(http);
            let builder = match region {
                Some(region) => builder.region(Region::new(region.to_owned())),
                None => builder,
            };
            let configured = aws::CREDENTIAL.iter().copied().flatten().any(|key| self.value(key).is_some());
            let builder = match (self.native(), configured) {
                (true, false) => builder,
                _ => {
                    let [id, secret] = self.keys(aws::CREDENTIAL, target)?;
                    builder.credentials_provider(Credentials::new(id, secret, self.value(aws::SESSION_TOKEN).map(str::to_owned), None, env!("CARGO_PKG_NAME")))
                }
            };
            Ok::<_, VendorsError>(builder.load().await)
        })
        .await
        .cloned()
    }

    pub async fn google(&self, target: impl core::fmt::Display) -> Result<credentials::Credentials, VendorsError> {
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
                result.map_err(sdk(Provider::Google, "build credential"))
            })
            .await?;
        Ok(credential.clone())
    }

    pub async fn azure(&self, target: impl core::fmt::Display) -> Result<&ResourceManager, VendorsError> {
        self.selected
            .azure
            .get_or_try_init(async || {
                let [tenant, id, secret] = [azure::TENANT, azure::CLIENT, azure::SECRET].map(|name| self.value(name));
                let configured = [tenant, id, secret].into_iter().any(|value| value.is_some());
                let client: Arc<dyn TokenCredential> = match (self.value(azure::TOKEN), tenant, id, secret) {
                    (Some(token), _, _, _) => return Ok(ResourceManager::bearer(token)),
                    (None, Some(tenant), Some(id), Some(secret)) =>
                        ClientSecretCredential::new(tenant, id.to_owned(), Secret::new(secret.to_owned()), None).map_err(sdk(Provider::Azure, "build client credential"))?,
                    _ if configured || !self.native() => return Err(self.missing_credential(azure::CREDENTIAL, target)),
                    _ if env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some() => WorkloadIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use workload identity"))?,
                    _ if ["IDENTITY_ENDPOINT", "MSI_ENDPOINT"].into_iter().any(|name| env::var_os(name).is_some())
                        || env::var("AZURE_TOKEN_CREDENTIALS").is_ok_and(|value| value.eq_ignore_ascii_case("ManagedIdentityCredential")) =>
                        ManagedIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use managed identity"))?,
                    _ => DeveloperToolsCredential::new(None).map_err(sdk(Provider::Azure, "use Azure developer credentials"))?,
                };
                Ok(ResourceManager::authenticated(client))
            })
            .await
    }

    pub fn incus(&self, spec: &incus::Machine) -> Result<IncusClient, VendorsError> {
        match &spec.endpoint {
            incus::Endpoint::Unix(socket) => IncusClient::unix(socket, spec.project.clone()),
            incus::Endpoint::Https(url) => {
                let identity = self.token(incus::CREDENTIAL, url)?;
                let identity = Identity::from_pem(identity.as_bytes()).map_err(sdk(Provider::Incus, "decode the Incus client identity"))?;
                let roots = self.value(incus::SERVER_CA).map(|pem| Certificate::from_pem_bundle(pem.as_bytes()).map_err(sdk(Provider::Incus, "decode the Incus server CA"))).transpose()?;
                let client = Client::builder().redirect(Policy::none()).https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(VendorsError::Client)?;
                IncusClient::new(client, url.clone(), spec.project.clone())
            }
        }
    }

    fn native(&self) -> bool { self.native && self.prefix.is_none() }
}
