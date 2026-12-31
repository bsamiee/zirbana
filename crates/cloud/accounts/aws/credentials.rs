use core::error;
use std::path::Path;

use aws_config::sts::{AssumeRoleProvider, AssumeRoleProviderBuilder};
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_config::{BehaviorVersion, meta::region::RegionProviderChain, provider_config::ProviderConfig};
use aws_credential_types::provider::{SharedCredentialsProvider, error::CredentialsError};
use aws_sdk_sts::operation::{assume_role::AssumeRoleError, assume_role_with_web_identity::AssumeRoleWithWebIdentityError};
use aws_smithy_runtime_api::client::{orchestrator::HttpResponse, result::SdkError};
use aws_types::{SdkConfig, region::Region};

use super::transport;
use crate::aws_sdk::{self, AccessKey, response_status};
use crate::errors::{Answer, Status, causes};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> SdkConfig {
    let region = RegionProviderChain::first_try(region.map(|region| Region::new(region.to_owned()))).or_default_provider();
    let config = aws_config::defaults(BehaviorVersion::latest()).region(region).http_client(transport()).load().await;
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

// --- [ANSWERS]

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let answer = aws_sdk::answer(cause)?;
    let refused = causes(cause).find_map(role_status);
    let is_missing = |failure: &CredentialsError| matches!(failure, CredentialsError::CredentialsNotLoaded(_) | CredentialsError::NonRecoverable(_) | CredentialsError::SourceExpired(_));
    let is_signed_out = refused.is_none() && causes(cause).filter_map(<dyn error::Error>::downcast_ref).any(is_missing);
    let remedy = is_signed_out.then_some("Run `aws login` or `aws sso login`, or set `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`");
    let status = refused.filter(|status| answer.status == Status::Unsent && !status.is_open()).unwrap_or(answer.status);
    Some(Answer { status, remedy, ..answer })
}

fn role_status(cause: &(dyn error::Error + 'static)) -> Option<Status> {
    let assumed = cause.downcast_ref::<SdkError<AssumeRoleError, HttpResponse>>().and_then(response_status);
    assumed.or_else(|| cause.downcast_ref::<SdkError<AssumeRoleWithWebIdentityError, HttpResponse>>().and_then(response_status))
}
