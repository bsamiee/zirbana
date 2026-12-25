use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::Builder;
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::http::HttpError;
use futures::future::join3;
use http::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{AccessKey, ThrottledAlone};
use zirbana_accounts::http::parse;
use zirbana_accounts::{ProviderError, present};

use super::{Identity, UserChange, Users};
use crate::client::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = "rustfs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Administration(pub(super) ObjectStorage);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    policy_name: Option<String>,
}

#[derive(Deserialize)]
struct Policy {
    policy: Value,
}

#[derive(Deserialize)]
struct Keys {
    accounts: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    #[serde(rename = "accessKey")]
    id: String,
    #[serde(rename = "accountStatus")]
    status: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn asking(method: Method, query: &[(&str, &str)]) -> impl Fn(HttpRequest) -> Result<HttpRequest, HttpError> + use<> {
    let query = query.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect::<Vec<_>>();
    move |mut request| {
        request.set_method(method.as_str())?;
        request.headers_mut().remove("content-length");
        request.set_uri(Serializer::for_suffix(request.uri().to_owned(), 0).extend_pairs(&query).finish())?;
        Ok(request)
    }
}

impl Administration {
    async fn read<T: DeserializeOwned>(&self, operation: &'static str, path: &str, query: &[(&str, &str)]) -> Result<Option<T>, ProviderError> {
        let Self(storage) = self;
        let request = storage.s3.get_object().bucket(ROOT).key(format!("admin/v3/{path}")).customize().map_request(asking(Method::GET, query));
        let Some(answer) = storage.read(operation, request.send()).await? else { return Ok(None) };
        let body = answer.body.collect().await.map_err(ProviderError::sdk(storage.provider, operation))?;
        parse(&body.into_bytes()).map(Some).map_err(ProviderError::sdk(storage.provider, operation))
    }

    async fn write(&self, operation: &'static str, method: Method, path: &str, query: &[(&str, &str)], body: Option<Value>) -> Result<(), ProviderError> {
        let Self(storage) = self;
        let body = body.map_or_default(|body| body.to_string().into_bytes());
        let request = storage.s3.put_object().bucket(ROOT).key(format!("admin/v3/{path}")).body(body.into()).customize().map_request(asking(method, query));
        storage.written(operation, request.config_override(Builder::new().retry_classifier(ThrottledAlone)).send()).await
    }

    async fn attach(&self, policy: &str, user: &str) -> Result<(), ProviderError> {
        self.write("attach the user's policy", Method::PUT, "set-user-or-group-policy", &[("policyName", policy), ("userOrGroup", user), ("isGroup", "false")], None).await
    }
}

#[async_trait]
impl Users for Administration {
    async fn identity(&self, name: &str) -> Result<Option<Identity>, ProviderError> {
        let (user, policy, keys) = join3(
            self.read::<User>("read the user", "user-info", &[("accessKey", name)]),
            self.read::<Policy>("read the user's policy", "info-canned-policy", &[("name", name)]),
            self.read::<Keys>("list the user's access keys", "list-service-accounts", &[("user", name)]),
        )
        .await;
        let (user, policy, keys) = (user?, policy?, keys?);
        Ok(user.map(|User { policy_name }| {
            let keys = keys.into_iter().flat_map(|keys| keys.accounts).map(|key| (key.id, if key.status == "on" { StatusType::Active } else { StatusType::Inactive }));
            Identity { keys: keys.collect(), policy: policy.filter(|_| policy_name.as_deref() == Some(name)).map(|held| held.policy) }
        }))
    }

    async fn change(&self, name: &str, change: &UserChange<'_>) -> Result<(), ProviderError> {
        match change {
            UserChange::Create => {
                let secret = Uuid::new_v4().simple().to_string();
                self.write("create the user", Method::PUT, "add-user", &[("accessKey", name)], Some(json!({ "secretKey": secret, "status": "enabled" }))).await
            }
            UserChange::PutPolicy(policy) => {
                self.write("write the user's policy", Method::PUT, "add-canned-policy", &[("name", name)], Some(policy.clone())).await?;
                self.attach(name, name).await
            }
            UserChange::CreateKey(AccessKey { id, secret, .. }) =>
                self.write("create the access key", Method::PUT, "add-service-accounts", &[], Some(json!({ "targetUser": name, "accessKey": id, "secretKey": secret }))).await,
            UserChange::ActivateKey(id) => self.write("activate the access key", Method::POST, "update-service-account", &[("accessKey", id)], Some(json!({ "newStatus": "on" }))).await,
            UserChange::DeleteKey(id) => self.write("delete the access key", Method::DELETE, "delete-service-accounts", &[("accessKey", id)], None).await,
            UserChange::Delete => {
                self.attach("", name).await?;
                self.write("delete the user's policy", Method::DELETE, "remove-canned-policy", &[("name", name)], None).await?;
                present(self.write("delete the user", Method::DELETE, "remove-user", &[("accessKey", name)], None).await).map(drop)
            }
        }
    }
}
