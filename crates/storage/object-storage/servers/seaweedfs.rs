use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::error::ProvideErrorMetadata;
use futures::future::join3;
use serde_json::json;
use url::form_urlencoded::Serializer;
use zirbana_accounts::aws_sdk::policies::Policy;
use zirbana_accounts::aws_sdk::{AccessKey, SafeMutationRetries, read_error, write_error};
use zirbana_accounts::{ProviderError, http::parse, present};

use super::{User, Users};
use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Seaweedfs {
    pub(super) storage: ObjectStorage,
    pub(super) client: aws_sdk_iam::Client,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Users for Seaweedfs {
    async fn find(&self, name: &str) -> Result<Option<User>, ProviderError> {
        let Self { storage, client } = self;
        let (user, policy) = (client.get_user().user_name(name), client.get_user_policy().user_name(name).policy_name(name));
        let keys = client.list_access_keys().user_name(name).into_paginator().items().send().try_collect();
        let (user, keys, policy) = join3(storage.read(user.send()), keys, storage.read(policy.send())).await;
        if user?.is_none() {
            return Ok(None);
        }
        let incomplete = || ProviderError::incomplete(storage.provider, format_args!("an access key of {name}"));
        let keys = keys.map_err(read_error(storage.provider))?.into_iter().map(|key| key.access_key_id.zip(key.status).ok_or_else(incomplete)).collect::<Result<_, _>>()?;
        let policy = policy?.map(|answer| parse(answer.policy_document.as_bytes())).transpose().map_err(ProviderError::sdk(storage.provider, "decode the user's policy"))?;
        Ok(Some(User { keys, policy }))
    }

    async fn create(&self, name: &str) -> Result<(), ProviderError> {
        match self.client.create_user().user_name(name).send().await {
            Err(error) if error.code() == Some("EntityAlreadyExists") => Ok(()),
            answer => answer.map(drop).map_err(write_error(self.storage.provider)),
        }
    }

    async fn put_policy(&self, name: &str, policy: &Policy) -> Result<(), ProviderError> {
        self.storage.write(self.client.put_user_policy().user_name(name).policy_name(name).policy_document(json!(policy).to_string()).send()).await
    }

    async fn create_key(&self, name: &str, AccessKey { id, secret, .. }: AccessKey<'_>) -> Result<(), ProviderError> {
        let chosen = [("AccessKeyId", id.to_owned()), ("SecretAccessKey", secret.to_owned())];
        let once = aws_sdk_iam::config::Builder::new().retry_classifier(SafeMutationRetries);
        let request = self.client.create_access_key().user_name(name).customize().config_override(once).mutate_request(move |request| {
            let form = request.body().bytes().map_or_default(String::from_utf8_lossy).into_owned();
            let form = Serializer::new(form).extend_pairs(&chosen).finish();
            request.headers_mut().insert("content-length", form.len().to_string());
            *request.body_mut() = form.into();
        });
        self.storage.write(request.send()).await
    }

    async fn activate_key(&self, name: &str, id: &str) -> Result<(), ProviderError> {
        self.storage.write(self.client.update_access_key().user_name(name).access_key_id(id).status(StatusType::Active).send()).await
    }

    async fn delete_key(&self, name: &str, id: &str) -> Result<(), ProviderError> {
        present(self.storage.write(self.client.delete_access_key().user_name(name).access_key_id(id).send()).await).map(drop)
    }

    async fn delete(&self, name: &str) -> Result<(), ProviderError> { present(self.storage.write(self.client.delete_user().user_name(name).send()).await).map(drop) }
}
