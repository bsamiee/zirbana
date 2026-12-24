use zirbana::hosting::HostedService;
use zirbana::provider::Store;
use zirbana_accounts::Location;
use zirbana_object_storage::buckets::backblaze::Buckets;
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};

use super::credentials::{BACKBLAZE, R2, R2_SESSION_TOKEN, S3, S3_SESSION_TOKEN, SPACES};
use super::{AccountError, Accounts};
use crate::DeploymentError;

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

    fn r2(&self, target: impl core::fmt::Display) -> Result<ObjectStorage, DeploymentError> {
        let [id, secret, endpoint] = self.keys(R2, target)?;
        Ok(ObjectStorage::cloudflare(endpoint, AccessKey { id, secret, session_token: self.value(R2_SESSION_TOKEN) }))
    }
}
