use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::error::ProvideErrorMetadata;
use futures::future::join3;
use serde_json::Value;
use url::form_urlencoded::Serializer;
use zirbana_accounts::aws_sdk::{AccessKey, SafeMutationRetries};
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
        const POLICY: &str = "read the user's policy";
        let Self { storage, client } = self;
        let reading = storage.read("read the user", client.get_user().user_name(name).send());
        let (user, keys, policy) = join3(reading, self.keys(name), storage.read(POLICY, client.get_user_policy().user_name(name).policy_name(name).send())).await;
        let user = user?.map(|_| {
            let policy = policy?.map(|answer| parse(answer.policy_document.as_bytes())).transpose().map_err(ProviderError::sdk(storage.provider, POLICY))?;
            Ok(User { keys: keys?, policy })
        });
        user.transpose()
    }

    async fn keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, ProviderError> {
        let listed = self.client.list_access_keys().user_name(name).into_paginator().items().send().try_collect().await;
        let listed = listed.map_err(self.storage.read_error("list the user's access keys"))?;
        let incomplete = || ProviderError::incomplete(self.storage.provider, format_args!("an access key of {name}"));
        listed.into_iter().map(|key| key.access_key_id.zip(key.status).ok_or_else(incomplete)).collect()
    }

    async fn create(&self, name: &str) -> Result<(), ProviderError> {
        match self.client.create_user().user_name(name).send().await {
            Err(error) if error.code() == Some("EntityAlreadyExists") => Ok(()),
            answer => answer.map(drop).map_err(self.storage.write_error("create the user")),
        }
    }

    async fn put_policy(&self, name: &str, policy: &Value) -> Result<(), ProviderError> {
        self.storage.write("write the user's policy", self.client.put_user_policy().user_name(name).policy_name(name).policy_document(policy.to_string()).send()).await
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
        self.storage.write("create the access key", request.send()).await
    }

    async fn activate_key(&self, name: &str, id: &str) -> Result<(), ProviderError> {
        self.storage.write("activate the access key", self.client.update_access_key().user_name(name).access_key_id(id).status(StatusType::Active).send()).await
    }

    async fn delete_key(&self, name: &str, id: &str) -> Result<(), ProviderError> {
        present(self.storage.write("delete the access key", self.client.delete_access_key().user_name(name).access_key_id(id).send()).await).map(drop)
    }

    async fn delete(&self, name: &str) -> Result<(), ProviderError> { present(self.storage.write("delete the user", self.client.delete_user().user_name(name).send()).await).map(drop) }
}
