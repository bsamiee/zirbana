use core::error;
use std::sync::Arc;

use google_cloud_auth::build_errors;
use google_cloud_auth::credentials::{AccessToken, AccessTokenCredentials, AccessTokenCredentialsProvider, Builder, CacheableResource, CredentialsProvider, external_account, service_account};
use google_cloud_gax::error::CredentialsError;
use http::{Extensions, HeaderMap};
use reqwest::Url;
use serde_json::Value;
use uuid::Uuid;

use super::{Client, PROVIDER};
use crate::errors::{ProviderError, Refusal, causes};
use crate::http::{Cache, parse};
use crate::provider::Login;

// --- [VALUES] --------------------------------------------------------------------------

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Clone, Copy)]
pub enum Credential<'credential> {
    ServiceAccount(#[debug(skip)] &'credential str),
    ExternalAccount(#[debug(skip)] &'credential str),
    ApplicationDefault,
}

#[derive(Debug, Clone)]
pub(super) enum Principal {
    Ambient,
    Configured(Option<String>),
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let decode = |json: &str| parse::<Value>(json.as_bytes()).map_err(ProviderError::sdk(PROVIDER, "decode credential"));
        let (built, principal, login) = match credential {
            Credential::ServiceAccount(json) => {
                let key = decode(json)?;
                let email = key.get("client_email").and_then(Value::as_str).map(str::to_owned);
                let access = service_account::AccessSpecifier::from_scopes([SCOPE]);
                (service_account::Builder::new(key).with_access_specifier(access).build_access_token_credentials(), Principal::Configured(email), Ok(Login::ServiceAccount(json.into())))
            }
            Credential::ExternalAccount(json) => {
                let source = decode(json)?;
                let impersonated = source.get("service_account_impersonation_url").and_then(|url| url.as_str()?.rsplit_once("/serviceAccounts/")?.1.strip_suffix(":generateAccessToken"));
                let principal = Principal::Configured(impersonated.map(str::to_owned));
                let refusal = Refusal::Unsupported("its login is an external account. Supply the key of a service account, or give the account to the machine");
                (external_account::Builder::new(source).with_scopes([SCOPE]).build_access_token_credentials(), principal, Err(refusal))
            }
            Credential::ApplicationDefault => (ApplicationDefault::scoped(SCOPE), Principal::Ambient, Ok(Login::Machine)),
        };
        let credentials = built.map_err(ProviderError::sdk(PROVIDER, "build credential"))?;
        Ok(Self { credentials, principal, credential_key: Uuid::new_v4().to_string().into(), login, cache: Cache::default() })
    }
}

#[derive(Debug)]
struct ApplicationDefault(AccessTokenCredentials);

impl ApplicationDefault {
    fn scoped(scope: &str) -> Result<AccessTokenCredentials, build_errors::Error> {
        Builder::default().with_scopes([scope]).build_access_token_credentials().map(|credentials| Self(credentials).into())
    }

    fn signed_out(failure: CredentialsError) -> CredentialsError {
        let is_metadata = |sent: &reqwest::Error| sent.is_connect() && sent.url().and_then(Url::host_str) == Some("metadata.google.internal");
        if !failure.is_transient() || causes(&failure).filter_map(<dyn error::Error>::downcast_ref).any(is_metadata) {
            let remedy = "Run `gcloud auth application-default login`";
            CredentialsError::from_source(false, ProviderError::SignedOut { provider: PROVIDER, remedy, source: Arc::new(failure) })
        } else {
            failure
        }
    }
}

impl CredentialsProvider for ApplicationDefault {
    async fn headers(&self, extensions: Extensions) -> Result<CacheableResource<HeaderMap>, CredentialsError> { self.0.headers(extensions).await.map_err(Self::signed_out) }

    async fn try_universe_domain(&self) -> Result<Option<String>, CredentialsError> { self.0.try_universe_domain().await.map_err(Self::signed_out) }
}

impl AccessTokenCredentialsProvider for ApplicationDefault {
    async fn access_token(&self) -> Result<AccessToken, CredentialsError> { self.0.access_token().await.map_err(Self::signed_out) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn bearer(credentials: &AccessTokenCredentials) -> Result<String, ProviderError> {
    credentials.access_token().await.map(|issued| issued.token).map_err(ProviderError::sdk(PROVIDER, "issue an access token"))
}

pub(super) async fn ambient_account() -> Result<Option<String>, ProviderError> {
    const NAME: &str = "name the signed-in account";
    match Builder::default().with_scopes([SCOPE]).build_signer() {
        Err(unsigned) if unsigned.is_not_supported() => {
            let login = ApplicationDefault::scoped("https://www.googleapis.com/auth/userinfo.email").map_err(ProviderError::sdk(PROVIDER, NAME))?;
            let client = crate::http::Client::hosted(PROVIDER, "https://openidconnect.googleapis.com/v1")?.authorized("Bearer", &bearer(&login).await?)?;
            Ok(client.get::<Value>(["userinfo"], &[]).await?.get("email").and_then(Value::as_str).map(str::to_owned))
        }
        signer => signer.map_err(ProviderError::sdk(PROVIDER, NAME))?.client_email().await.map(Some).map_err(ProviderError::sdk(PROVIDER, NAME)),
    }
}
