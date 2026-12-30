use std::{path::Path, sync::Arc};

use aws_config::sts::{AssumeRoleProvider, AssumeRoleProviderBuilder};
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_config::{BehaviorVersion, meta::region::RegionProviderChain, provider_config::ProviderConfig};
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider, error::CredentialsError, future};
use aws_types::{SdkConfig, region::Region, sdk_config};

use super::transport;
use crate::aws_sdk::{AccessKey, role_status};
use crate::errors::{ProviderError, causes};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const SESSION: &str = "resource-operations";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    Key(AccessKey<'credential>),
    WebIdentity { role: &'credential str, token_file: &'credential Path },
    AssumeRole { role: &'credential str, external_id: Option<&'credential str> },
    Environment,
}

#[derive(Debug)]
struct DefaultCredentials(SharedCredentialsProvider);

impl DefaultCredentials {
    fn missing_login(failure: &CredentialsError) -> Option<fn(ProviderError) -> CredentialsError> {
        let is_role_refused = causes(failure).any(|cause| role_status(cause).is_some());
        causes(failure).filter(|_| !is_role_refused).find_map(|cause| {
            let kind: fn(ProviderError) -> CredentialsError = match cause.downcast_ref::<CredentialsError>()? {
                CredentialsError::CredentialsNotLoaded(_) => CredentialsError::not_loaded,
                CredentialsError::NonRecoverable(_) => CredentialsError::non_recoverable,
                CredentialsError::SourceExpired(_) => CredentialsError::source_expired,
                _ => return None,
            };
            Some(kind)
        })
    }
}

impl ProvideCredentials for DefaultCredentials {
    fn provide_credentials<'provider>(&'provider self) -> future::ProvideCredentials<'provider>
    where Self: 'provider {
        future::ProvideCredentials::new(async {
            let remedy = "Run `aws login` or `aws sso login`, or set `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`";
            self.0.provide_credentials().await.map_err(|failure| match Self::missing_login(&failure) {
                Some(kind) => kind(ProviderError::SignedOut { provider: Provider::Aws, remedy, source: Arc::new(failure) }),
                None => failure,
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> SdkConfig {
    let region = RegionProviderChain::first_try(region.map(|region| Region::new(region.to_owned()))).or_default_provider();
    let config = aws_config::defaults(BehaviorVersion::latest()).region(region).http_client(transport()).load().await;
    let chain = config.credentials_provider().map(|chain| SharedCredentialsProvider::new(DefaultCredentials(chain)));
    let config = chain.into_iter().fold(config.into_builder(), sdk_config::Builder::credentials_provider).build();
    let credentials = match credential {
        Credential::Environment => return config,
        Credential::Key(key) => SharedCredentialsProvider::new(key.credentials()),
        Credential::WebIdentity { role, token_file } => {
            let identity = StaticConfiguration { web_identity_token_file: token_file.to_path_buf(), role_arn: role.to_owned(), session_name: SESSION.to_owned() };
            let settings = ProviderConfig::default().with_region(config.region().cloned()).with_http_client(transport());
            SharedCredentialsProvider::new(web_identity_token::Builder::default().configure(&settings).static_configuration(identity).build())
        }
        Credential::AssumeRole { role, external_id } => {
            let provider = AssumeRoleProvider::builder(role).session_name(SESSION).configure(&config);
            let provider = external_id.into_iter().fold(provider, AssumeRoleProviderBuilder::external_id);
            SharedCredentialsProvider::new(provider.build().await)
        }
    };
    config.into_builder().credentials_provider(credentials).build()
}
