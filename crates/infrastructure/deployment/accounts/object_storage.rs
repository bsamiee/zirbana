use core::time::Duration;
use std::sync::Arc;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use object_store::aws::{AmazonS3, AmazonS3Builder, AwsCredential};
use object_store::{CredentialProvider, StaticCredentialProvider};
use tokio::sync::Mutex;
use zirbana::errors::{Site, Subject};
use zirbana::hosting::HostedService;
use zirbana::provider::Store;
use zirbana_accounts::Location;
use zirbana_object_storage::buckets::backblaze::Buckets;
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};
use zirbana_state::StateFailure;

use super::credentials::{BACKBLAZE, R2, R2_SESSION_TOKEN, S3, S3_SESSION_TOKEN, SPACES};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [CREDENTIALS] ---------------------------------------------------------------------

#[derive(Debug)]
struct SharedCredentials {
    provider: SharedCredentialsProvider,
    held: Mutex<Option<Credentials>>,
}

#[async_trait]
impl CredentialProvider for SharedCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        const MARGIN: Duration = Duration::from_mins(5);
        let mut held = self.held.lock().await;
        let current = held
            .take()
            .filter(|held| held.expiry().is_none_or(|expiry| expiry.checked_sub(MARGIN).is_some_and(|renewal| Timestamp::try_from(renewal).is_ok_and(|renewal| Timestamp::now() < renewal))));
        let credentials = match current {
            Some(credentials) => credentials,
            None => self.provider.provide_credentials().await.map_err(|source| object_store::Error::Generic { store: "S3", source: source.into() })?,
        };
        let credentials = held.insert(credentials);
        Ok(Arc::new(AwsCredential { key_id: credentials.access_key_id().to_owned(), secret_key: credentials.secret_access_key().to_owned(), token: credentials.session_token().map(str::to_owned) }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn service_storage(&self, offering: &HostedService) -> Result<Option<ObjectStorage>, DeploymentError> {
        let accounts = self.scope(offering.credential_scope());
        let storage = match offering {
            HostedService::AwsObjectStorage(spec) => ObjectStorage::aws(&accounts.aws(&spec.region, offering).await?, Location { region: Some(spec.region.clone()), zone: None }),
            HostedService::DigitaloceanSpaces(spec) => {
                let [id, secret] = accounts.keys(SPACES, offering)?;
                ObjectStorage::digitalocean(&spec.region, AccessKey { id, secret, session_token: None })
            }
            HostedService::CloudflareR2 {} => accounts.r2(offering)?,
            HostedService::AwsRds(_) | HostedService::AzurePostgres(_) | HostedService::GoogleCloudSql(_) | HostedService::DigitaloceanPostgres(_) | HostedService::DopplerProject {} =>
                return Ok(None),
        };
        Ok(Some(storage))
    }

    pub(crate) async fn bucket_storage(&self, bucket: &Store) -> Result<ObjectStorage, DeploymentError> {
        let accounts = self.scope(bucket.credential_scope());
        let name = bucket.name();
        match bucket {
            Store::Aws(spec) => Ok(ObjectStorage::aws(&accounts.aws_in(spec.region.as_deref(), name).await?, Location { region: spec.region.clone(), zone: None })),
            Store::Cloudflare(_) => accounts.r2(name),
            Store::Compatible(spec) => {
                let [id, secret] = accounts.keys(S3, name)?;
                let key = AccessKey { id, secret, session_token: accounts.value(S3_SESSION_TOKEN) };
                Ok(ObjectStorage::compatible(spec.endpoint.as_ref().as_str(), &spec.region, key, AddressingStyle::Path))
            }
            Store::Backblaze(_) => {
                let [id, secret] = accounts.keys(BACKBLAZE, name)?;
                Ok(Buckets::connect(AccessKey { id, secret, session_token: None }).await?.storage().clone())
            }
            Store::Google(_) | Store::Azure(_) | Store::Postgres(_) => Err(AccountError::Unavailable { target: name.to_owned(), missing: "a store this engine can open" }.into()),
        }
    }

    pub(crate) async fn state_bucket(&self, bucket: &Store) -> Result<AmazonS3, DeploymentError> {
        let accounts = self.scope(bucket.credential_scope());
        let name = bucket.name();
        let builder = AmazonS3Builder::new().with_bucket_name(name).with_allow_http(true);
        let keyed = |[id, secret]: [&str; 2], token: Option<&str>| {
            let credential = AwsCredential { key_id: id.to_owned(), secret_key: secret.to_owned(), token: token.map(str::to_owned) };
            builder.clone().with_credentials(Arc::new(StaticCredentialProvider::new(credential)))
        };
        let builder = match bucket {
            Store::Aws(spec) => {
                let config = accounts.aws_in(spec.region.as_deref(), name).await?;
                let missing = || DeploymentError::Unset(NEVec::new(Site::from(Subject::Backend).key("state").refuse(format!("needs `AWS_REGION` for bucket `{name}`, which is not set"))));
                let region = config.region().filter(|region| !region.as_ref().is_empty()).ok_or_else(missing)?.to_string();
                let credentials = config.credentials_provider().map(|provider| SharedCredentials { provider, held: Mutex::default() });
                let builder = config.endpoint_url().map_or_else(|| builder.clone(), |endpoint| builder.clone().with_endpoint(endpoint)).with_region(region);
                credentials.into_iter().fold(builder, |builder, credentials| builder.with_credentials(Arc::new(credentials)))
            }
            Store::Cloudflare(_) => {
                let [id, secret, endpoint] = accounts.keys(R2, name)?;
                keyed([id, secret], accounts.value(R2_SESSION_TOKEN)).with_endpoint(endpoint).with_region("auto")
            }
            Store::Compatible(spec) => keyed(accounts.keys(S3, name)?, accounts.value(S3_SESSION_TOKEN)).with_endpoint(spec.endpoint.as_ref().as_str()).with_region(&spec.region),
            Store::Backblaze(_) => return Err(StateFailure::Unconditional { store: format!("Backblaze B2 bucket `{name}`") }.into()),
            Store::Google(_) | Store::Azure(_) | Store::Postgres(_) => return Err(AccountError::Unavailable { target: name.to_owned(), missing: "a store this engine can open" }.into()),
        };
        Ok(builder.build().map_err(StateFailure::from)?)
    }

    fn r2(&self, target: impl core::fmt::Display) -> Result<ObjectStorage, DeploymentError> {
        let [id, secret, endpoint] = self.keys(R2, target)?;
        Ok(ObjectStorage::cloudflare(endpoint, AccessKey { id, secret, session_token: self.value(R2_SESSION_TOKEN) }))
    }
}
