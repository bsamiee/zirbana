use std::collections::BTreeMap;
use std::env;
use std::sync::Arc;

use aws_config::BehaviorVersion;
use aws_sdk_ec2::config::{Credentials, Region};
use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use azure_core::credentials::{Secret, TokenCredential};
use azure_identity::{ClientSecretCredential, DeveloperToolsCredential, ManagedIdentityCredential, WorkloadIdentityCredential};
use google_cloud_auth::credentials::{self, external_account, service_account};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
use zirbana_document::{aws, azure, google, read};

use crate::azure::ResourceManager;
use crate::{Provider, VendorsError, sdk};

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Accounts<'secrets> {
    names: &'secrets BTreeMap<String, SecretString>,
    native: bool,
    aws: OnceCell<SdkConfig>,
    google: OnceCell<credentials::Credentials>,
    azure: OnceCell<ResourceManager>,
}

impl<'secrets> Accounts<'secrets> {
    #[must_use]
    pub fn new(names: &'secrets BTreeMap<String, SecretString>, native: bool) -> Self { Self { names, native, aws: OnceCell::new(), google: OnceCell::new(), azure: OnceCell::new() } }

    pub(super) fn value(&self, name: &str) -> Option<&'secrets str> { self.names.get(name).map(SecretString::expose_secret).filter(|value| !value.is_empty()) }

    pub(super) fn select(&self, alternatives: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<Vec<&'secrets str>, VendorsError> {
        let selected = alternatives.iter().find_map(|set| set.iter().map(|name| self.value(name)).collect());
        selected.ok_or_else(|| VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::Secret::Credential(alternatives) })
    }

    pub(super) fn token(&self, options: &'static [&'static [&'static str]], target: impl core::fmt::Display) -> Result<&'secrets str, VendorsError> {
        options
            .iter()
            .find_map(|names| match names {
                [name] => self.value(name),
                _ => None,
            })
            .ok_or_else(|| VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::Secret::Credential(options) })
    }

    pub(super) async fn aws(&self, region: &str, target: impl core::fmt::Display) -> Result<SdkConfig, VendorsError> {
        let region = Region::new(region.to_owned());
        let config = self
            .aws
            .get_or_try_init(async || {
                let http = aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https();
                let builder = aws_config::defaults(BehaviorVersion::latest()).http_client(http).region(region.clone());
                let configured = aws::CREDENTIAL.iter().copied().flatten().any(|key| self.value(key).is_some());
                let builder = match (self.native, configured) {
                    (true, false) => builder,
                    _ => {
                        let keys = self.select(aws::CREDENTIAL, target)?;
                        let [id, secret] = keys.as_slice() else { return Err(sdk(Provider::Aws, "read credentials")("incomplete key pair")) };
                        builder.credentials_provider(Credentials::new(*id, *secret, self.value(aws::SESSION_TOKEN).map(str::to_owned), None, env!("CARGO_PKG_NAME")))
                    }
                };
                Ok::<_, VendorsError>(builder.load().await)
            })
            .await?;
        Ok(config.to_builder().region(region).build())
    }

    pub(super) async fn google(&self, target: impl core::fmt::Display) -> Result<credentials::Credentials, VendorsError> {
        const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
        let decode = |json: &str| read(json.as_bytes()).map_err(sdk(Provider::Google, "decode credential"));
        let credential = self
            .google
            .get_or_try_init(async || {
                let result = match (self.value(google::SERVICE_ACCOUNT), self.value(google::EXTERNAL_ACCOUNT)) {
                    (Some(json), _) => service_account::Builder::new(decode(json)?).with_access_specifier(service_account::AccessSpecifier::from_scopes([SCOPE])).build(),
                    (_, Some(json)) => external_account::Builder::new(decode(json)?).with_scopes([SCOPE]).build(),
                    _ if self.native => credentials::Builder::default().with_scopes([SCOPE]).build(),
                    _ => return Err(VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::Secret::Credential(google::CREDENTIAL) }),
                };
                result.map_err(sdk(Provider::Google, "build credential"))
            })
            .await?;
        Ok(credential.clone())
    }

    pub(super) async fn azure(&self, target: impl core::fmt::Display) -> Result<&ResourceManager, VendorsError> {
        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Identity {
            Managed,
            Workload,
        }
        self.azure
            .get_or_try_init(async || {
                let configured = self.value(azure::TENANT).zip(self.value(azure::CLIENT)).zip(self.value(azure::SECRET));
                let client: Arc<dyn TokenCredential> = match (self.value(azure::TOKEN), configured) {
                    (Some(token), _) => return Ok(ResourceManager::bearer(token)),
                    (_, Some(((tenant, id), secret))) =>
                        ClientSecretCredential::new(tenant, id.to_owned(), Secret::new(secret.to_owned()), None).map_err(sdk(Provider::Azure, "build client credential"))?,
                    _ if !self.native => return Err(VendorsError::MissingCredential { target: target.to_string(), credential: zirbana_document::Secret::Credential(azure::CREDENTIAL) }),
                    _ => match env::vars_os()
                        .filter_map(|(name, value)| match name.to_str()? {
                            "AZURE_FEDERATED_TOKEN_FILE" => Some(Identity::Workload),
                            "IDENTITY_ENDPOINT" | "MSI_ENDPOINT" => Some(Identity::Managed),
                            "AZURE_TOKEN_CREDENTIALS" if value.to_str()?.eq_ignore_ascii_case("ManagedIdentityCredential") => Some(Identity::Managed),
                            _ => None,
                        })
                        .max()
                    {
                        Some(Identity::Workload) => WorkloadIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use workload identity"))?,
                        Some(Identity::Managed) => ManagedIdentityCredential::new(None).map_err(sdk(Provider::Azure, "use managed identity"))?,
                        None => DeveloperToolsCredential::new(None).map_err(sdk(Provider::Azure, "use Azure developer credentials"))?,
                    },
                };
                Ok(ResourceManager::authenticated(client))
            })
            .await
    }
}
