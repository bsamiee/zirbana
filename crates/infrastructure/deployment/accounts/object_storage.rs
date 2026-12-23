use zirbana::provider::ExistingBucket;
use zirbana::service::Form;
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};

use super::Accounts;
use super::credentials::{BACKBLAZE, R2, R2_SESSION_TOKEN, S3, S3_SESSION_TOKEN, SPACES};
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn service_storage(&self, form: &Form) -> Result<Option<ObjectStorage>, DeploymentError> {
        let accounts = self.scope(form.credential_scope());
        let storage = match form {
            Form::AwsObjectStorage(spec) => ObjectStorage::aws(&accounts.aws(&spec.region, form).await?),
            Form::DigitaloceanSpaces(spec) => {
                let [id, secret] = accounts.keys(SPACES, form)?;
                ObjectStorage::digitalocean(&spec.region, AccessKey { id, secret, session_token: None })?
            }
            Form::CloudflareR2 => accounts.r2(form)?,
            Form::AwsRds(_) | Form::AzurePostgres(_) | Form::GoogleCloudSql(_) | Form::DigitaloceanPostgres(_) | Form::DopplerProject => return Ok(None),
        };
        Ok(Some(storage))
    }

    pub(crate) async fn bucket_storage(&self, bucket: &ExistingBucket) -> Result<ObjectStorage, DeploymentError> {
        let accounts = self.scope(bucket.credential_scope());
        let name = bucket.name();
        match bucket {
            ExistingBucket::Aws(spec) => Ok(ObjectStorage::aws(&accounts.aws_in(spec.region.as_deref(), name).await?)),
            ExistingBucket::Cloudflare(_) => accounts.r2(name),
            ExistingBucket::Compatible(spec) => {
                let [id, secret] = accounts.keys(S3, name)?;
                let key = AccessKey { id, secret, session_token: accounts.value(S3_SESSION_TOKEN) };
                Ok(ObjectStorage::compatible(spec.endpoint.as_ref().as_str(), &spec.region, key, AddressingStyle::Path))
            }
            ExistingBucket::Backblaze(_) => {
                let [id, secret] = accounts.keys(BACKBLAZE, name)?;
                Ok(ObjectStorage::backblaze(AccessKey { id, secret, session_token: None }).await?)
            }
        }
    }

    fn r2(&self, target: impl core::fmt::Display) -> Result<ObjectStorage, DeploymentError> {
        let [id, secret, endpoint] = self.keys(R2, target)?;
        Ok(ObjectStorage::cloudflare(endpoint, AccessKey { id, secret, session_token: self.value(R2_SESSION_TOKEN) })?)
    }
}
