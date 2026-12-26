use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::error::ProvideErrorMetadata;
use futures::future::join3;
use serde_json::json;
use url::form_urlencoded::Serializer;
use zirbana_accounts::aws_sdk::{AccessKey, SafeMutationRetries};
use zirbana_accounts::{ProviderError, http::parse, present};

use super::{UserChange, UserIdentity, Users};
use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Seaweedfs {
    pub(super) storage: ObjectStorage,
    pub(super) client: aws_sdk_iam::Client,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn administrators<'key>(user: &str, keys: impl IntoIterator<Item = AccessKey<'key>>) -> Vec<u8> {
    let credentials = keys.into_iter().map(|key| json!({ "accessKey": key.id, "secretKey": key.secret })).collect::<Vec<_>>();
    json!({ "identities": [{ "name": user, "actions": ["Admin"], "credentials": credentials }] }).to_string().into_bytes()
}

#[must_use]
pub fn administrator<'config>(config: &'config serde_json::Value, user: &str) -> Option<AccessKey<'config>> {
    let identity = config.get("identities")?.as_array()?.iter().find(|identity| {
        identity.get("name").and_then(serde_json::Value::as_str) == Some(user)
            && identity.get("actions").and_then(serde_json::Value::as_array).is_some_and(|actions| actions.iter().any(|action| action == "Admin"))
    })?;
    let key = identity.get("credentials")?.as_array()?.first()?;
    let read = |field: &str| key.get(field)?.as_str().filter(|value| !value.is_empty());
    Some(AccessKey { id: read("accessKey")?, secret: read("secretKey")?, session_token: None })
}

#[async_trait]
impl Users for Seaweedfs {
    async fn identity(&self, name: &str) -> Result<Option<UserIdentity>, ProviderError> {
        const POLICY: &str = "read the user's policy";
        let (Self { storage, client }, provider) = (self, self.storage.provider);
        let (user, listed, policy) = join3(
            storage.read("read the user", client.get_user().user_name(name).send()),
            client.list_access_keys().user_name(name).into_paginator().items().send().try_collect(),
            storage.read(POLICY, client.get_user_policy().user_name(name).policy_name(name).send()),
        )
        .await;
        let identified = user?.map(|_| {
            let keys: Vec<_> = listed.map_err(storage.read_error("list the user's access keys"))?;
            let keys = keys.into_iter().map(|key| key.access_key_id.zip(key.status).ok_or_else(|| ProviderError::incomplete(provider, format_args!("an access key of {name}"))));
            let policy = policy?.map(|held| parse(held.policy_document.as_bytes())).transpose().map_err(ProviderError::sdk(provider, POLICY))?;
            Ok(UserIdentity { keys: keys.collect::<Result<_, _>>()?, policy })
        });
        identified.transpose()
    }

    async fn change(&self, name: &str, change: &UserChange<'_>) -> Result<(), ProviderError> {
        let (storage, iam) = (&self.storage, &self.client);
        match change {
            UserChange::Create => match iam.create_user().user_name(name).send().await {
                Err(error) if error.code() == Some("EntityAlreadyExists") => Ok(()),
                answer => answer.map(drop).map_err(storage.write_error("create the user")),
            },
            UserChange::PutPolicy(policy) => storage.write("write the user's policy", iam.put_user_policy().user_name(name).policy_name(name).policy_document(policy.to_string()).send()).await,
            UserChange::CreateKey(AccessKey { id, secret, .. }) => {
                let stated = [("AccessKeyId", (*id).to_owned()), ("SecretAccessKey", (*secret).to_owned())];
                let once = aws_sdk_iam::config::Builder::new().retry_classifier(SafeMutationRetries);
                let request = iam.create_access_key().user_name(name).customize().config_override(once).mutate_request(move |request| {
                    let form = request.body().bytes().map_or_default(String::from_utf8_lossy).into_owned();
                    let form = Serializer::new(form).extend_pairs(&stated).finish();
                    request.headers_mut().insert("content-length", form.len().to_string());
                    *request.body_mut() = form.into();
                });
                storage.write("create the access key", request.send()).await
            }
            UserChange::ActivateKey(id) => storage.write("activate the access key", iam.update_access_key().user_name(name).access_key_id(*id).status(StatusType::Active).send()).await,
            UserChange::DeleteKey(id) => storage.write("delete the access key", iam.delete_access_key().user_name(name).access_key_id(id).send()).await,
            UserChange::Delete => present(storage.write("delete the user", iam.delete_user().user_name(name).send()).await).map(drop),
        }
    }
}
