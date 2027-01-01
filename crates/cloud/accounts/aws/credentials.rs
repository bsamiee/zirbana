use core::error;
use std::path::Path;

use aws_config::sts::{AssumeRoleProvider, AssumeRoleProviderBuilder};
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_config::{BehaviorVersion, meta::region::RegionProviderChain, provider_config::ProviderConfig};
use aws_credential_types::provider::SharedCredentialsProvider;
use aws_sdk_sts::operation::{assume_role::AssumeRoleError, assume_role_with_web_identity::AssumeRoleWithWebIdentityError};
use aws_smithy_runtime_api::client::{orchestrator::HttpResponse, result::SdkError};
use aws_types::region::Region;

use super::{Account, transport};
use crate::aws_sdk::{AccessKey, response_status};
use crate::errors::{Refusal, Status};
use crate::resource::Location;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    Key(AccessKey<'credential>),
    WebIdentity { role: &'credential str, token_file: &'credential Path },
    AssumeRole { role: &'credential str, external_id: Option<&'credential str> },
    Environment,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> Self {
        const SESSION: &str = "resource-operations";
        const ROLE: Refusal = Refusal::Unsupported("its login takes on a role. Supply an access key, or give the role to the machine");
        let location = Location { region: region.map(str::to_owned), zone: None };
        let region = RegionProviderChain::first_try(location.region.clone().map(Region::new)).or_default_provider();
        let config = aws_config::defaults(BehaviorVersion::latest()).region(region).http_client(transport()).load().await;
        let (credentials, login) = match credential {
            Credential::Environment => return Self::new(&config, location),
            Credential::Key(key) => (SharedCredentialsProvider::new(key.credentials()), key.login()),
            Credential::WebIdentity { role, token_file } => {
                let identity = StaticConfiguration { web_identity_token_file: token_file.to_path_buf(), role_arn: role.to_owned(), session_name: SESSION.to_owned() };
                let settings = ProviderConfig::default().with_region(config.region().cloned()).with_http_client(transport());
                (SharedCredentialsProvider::new(web_identity_token::Builder::default().configure(&settings).static_configuration(identity).build()), Err(ROLE))
            }
            Credential::AssumeRole { role, external_id } => {
                let provider = AssumeRoleProvider::builder(role).session_name(SESSION).configure(&config);
                let provider = external_id.into_iter().fold(provider, AssumeRoleProviderBuilder::external_id);
                (SharedCredentialsProvider::new(provider.build().await), Err(ROLE))
            }
        };
        Self { login, ..Self::new(&config.into_builder().credentials_provider(credentials).build(), location) }
    }
}

pub(crate) fn role_status(cause: &(dyn error::Error + 'static)) -> Option<Status> {
    let assumed = cause.downcast_ref::<SdkError<AssumeRoleError, HttpResponse>>().and_then(response_status);
    assumed.or_else(|| cause.downcast_ref::<SdkError<AssumeRoleWithWebIdentityError, HttpResponse>>().and_then(response_status))
}
