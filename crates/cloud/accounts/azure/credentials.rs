use core::time::Duration;
use std::{collections::BTreeMap, env, path::Path, sync::Arc};

use async_trait::async_trait;
use azure_core::cloud::CloudConfiguration;
use azure_core::credentials::{AccessToken, Secret, TokenCredential, TokenRequestOptions};
use azure_core::error::{Error, ErrorKind};
use azure_core::http::{ClientMethodOptions, ClientOptions};
use azure_core::time::OffsetDateTime;
use azure_identity::{
    ClientAssertion, ClientAssertionCredential, ClientAssertionCredentialOptions, ClientSecretCredential, ClientSecretCredentialOptions, DeveloperToolsCredential, ManagedIdentityCredential,
    ManagedIdentityCredentialOptions, UserAssignedId, WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use tokio::sync::Mutex;

use super::PROVIDER;
use crate::errors::ProviderError;
use crate::github::Identity;
use crate::http::{Grant, Issuer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(#[debug(skip)] &'credential str),
    ClientSecret {
        tenant: &'credential str,
        client: &'credential str,
        #[debug(skip)]
        secret: &'credential str,
    },
    WorkloadIdentity {
        tenant: &'credential str,
        client: &'credential str,
        token_file: &'credential Path,
    },
    GitHub {
        tenant: &'credential str,
        client: &'credential str,
        audience: Option<&'credential str>,
        identity: &'credential Identity,
    },
    ManagedIdentity {
        client: Option<&'credential str>,
    },
    Environment,
}

impl Credential<'_> {
    pub(super) fn cloud(self, authority_host: Option<&str>) -> Result<CloudConfiguration, ProviderError> {
        let host = authority_host.filter(|host| !host.trim().is_empty()).map(str::to_owned);
        let host = host.or_else(|| matches!(self, Self::Environment).then(|| variable("AZURE_AUTHORITY_HOST")).flatten());
        match host.as_deref().map(|host| host.trim_start_matches("https://").trim_end_matches('/')) {
            None | Some("login.microsoftonline.com") => Ok(CloudConfiguration::AzurePublic),
            Some("login.microsoftonline.us") => Ok(CloudConfiguration::AzureGovernment),
            Some("login.chinacloudapi.cn" | "login.partner.microsoftonline.cn") => Ok(CloudConfiguration::AzureChina),
            Some(host) => Err(PROVIDER.refuse(host, "it names no known Azure authority host")),
        }
    }

    pub(super) fn connect(self, client_options: ClientOptions) -> Result<Arc<dyn TokenCredential>, ProviderError> {
        Ok(match self {
            Self::AccessToken(token) => Arc::new(IssuedToken(Secret::new(token.to_owned()))),
            Self::ClientSecret { tenant, client, secret } => {
                let options = ClientSecretCredentialOptions { client_options };
                ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), Some(options)).map_err(ProviderError::sdk(PROVIDER, "build client credential"))?
            }
            Self::WorkloadIdentity { tenant, client, token_file } => {
                let ([tenant_id, client_id], token_file_path) = ([tenant, client].map(|id| Some(id.to_owned())), Some(token_file.to_path_buf()));
                let credential_options = ClientAssertionCredentialOptions { client_options };
                let options = WorkloadIdentityCredentialOptions { credential_options, tenant_id, client_id, token_file_path, ..Default::default() };
                WorkloadIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use workload identity"))?
            }
            Self::GitHub { tenant, client, audience, identity } => {
                let assertion = GitHubAssertion { identity: identity.clone(), audience: audience.filter(|value| !value.trim().is_empty()).unwrap_or("api://AzureADTokenExchange").to_owned() };
                let options = ClientAssertionCredentialOptions { client_options };
                ClientAssertionCredential::new(tenant.to_owned(), client.to_owned(), assertion, Some(options)).map_err(ProviderError::sdk(PROVIDER, "use GitHub workload identity"))?
            }
            Self::ManagedIdentity { client } => {
                let options = ManagedIdentityCredentialOptions { user_assigned_id: client.map(|client| UserAssignedId::ClientId(client.to_owned())), client_options };
                ManagedIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use managed identity"))?
            }
            Self::Environment => {
                let selected = variable("AZURE_TOKEN_CREDENTIALS").unwrap_or_default();
                let is_tried = |name: &str| selected.is_empty() || selected.eq_ignore_ascii_case("prod") || selected.eq_ignore_ascii_case(name);
                let variables = ["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET", "AZURE_FEDERATED_TOKEN_FILE"].map(variable);
                match variables.each_ref().map(Option::as_deref) {
                    [Some(tenant), Some(client), Some(secret), _] if is_tried("environmentcredential") => Credential::ClientSecret { tenant, client, secret }.connect(client_options)?,
                    [tenant, client, _, Some(token_file)] if is_tried("workloadidentitycredential") => {
                        let (tenant, client) = tenant.zip(client).ok_or_else(|| PROVIDER.refuse(token_file, "a workload identity needs AZURE_TENANT_ID and AZURE_CLIENT_ID beside its token file"))?;
                        Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) }.connect(client_options)?
                    }
                    [_, client, ..] if is_tried("managedidentitycredential") && (!selected.is_empty() || variable("IDENTITY_ENDPOINT").is_some()) =>
                        Credential::ManagedIdentity { client }.connect(client_options)?,
                    _ => {
                        let tools = DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use Azure developer credentials"))?;
                        Arc::new(DeveloperTools { tools, issued: Mutex::default() })
                    }
                }
            }
        })
    }
}

#[derive(Debug)]
pub(super) struct Login {
    pub(super) credential: Arc<dyn TokenCredential>,
    pub(super) scope: String,
}

#[async_trait]
impl Issuer for Login {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        let issued = self.credential.get_token(&[&self.scope], None).await.map_err(ProviderError::sdk(PROVIDER, "issue an access token"))?;
        Grant::new(PROVIDER, "Bearer", issued.token.secret(), Some((issued.expires_on - OffsetDateTime::now_utc()).try_into().unwrap_or_default()))
    }
}

#[derive(Debug)]
struct IssuedToken(Secret);

#[async_trait]
impl TokenCredential for IssuedToken {
    async fn get_token(&self, _: &[&str], _: Option<TokenRequestOptions<'_>>) -> azure_core::Result<AccessToken> {
        Ok(AccessToken::new(self.0.clone(), OffsetDateTime::now_utc() + Duration::from_hours(1)))
    }
}

#[derive(Debug)]
struct GitHubAssertion {
    identity: Identity,
    audience: String,
}

#[async_trait]
impl ClientAssertion for GitHubAssertion {
    async fn secret(&self, _: Option<ClientMethodOptions<'_>>) -> azure_core::Result<String> { self.identity.token(&self.audience).await.map_err(|source| Error::new(ErrorKind::Credential, source)) }
}

#[derive(Debug)]
struct DeveloperTools {
    tools: Arc<DeveloperToolsCredential>,
    issued: Mutex<BTreeMap<Vec<String>, AccessToken>>,
}

#[async_trait]
impl TokenCredential for DeveloperTools {
    async fn get_token(&self, scopes: &[&str], options: Option<TokenRequestOptions<'_>>) -> azure_core::Result<AccessToken> {
        const MARGIN: Duration = Duration::from_mins(5);
        let requested = scopes.iter().map(ToString::to_string).collect::<Vec<_>>();
        let mut issued = self.issued.lock().await;
        let current = issued.get(&requested).filter(|token| token.expires_on > OffsetDateTime::now_utc() + MARGIN).cloned();
        match current {
            Some(token) => Ok(token),
            None => {
                let signed_out = |failure: Error| ProviderError::SignedOut { provider: PROVIDER, remedy: "Run `az login`", source: Arc::new(failure) };
                let token = self.tools.get_token(scopes, options).await.map_err(|failure| Error::new(ErrorKind::Credential, signed_out(failure)))?;
                issued.insert(requested, token.clone());
                Ok(token)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn variable(name: &str) -> Option<String> { env::var(name).ok().filter(|value| !value.trim().is_empty()) }
