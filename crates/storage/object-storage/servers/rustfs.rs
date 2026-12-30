use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::Builder;
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, http::HttpError};
use futures::future::join3;
use http::Method;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{AccessKey, SafeMutationRetries};
use zirbana_accounts::{ProviderError, http::parse, present};

use super::{User, Users};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = "rustfs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Rustfs(pub(super) ObjectStorage);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserInfo {
    policy_name: Option<String>,
}

#[derive(Deserialize)]
struct CannedPolicy {
    policy: Value,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PolicyEntities {
    policy_mappings: Vec<PolicyMapping>,
}

#[derive(Deserialize)]
struct PolicyMapping {
    users: Vec<String>,
    groups: Vec<String>,
}

#[derive(Default, Deserialize)]
struct ServiceAccounts {
    accounts: Vec<ServiceAccount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceAccount {
    access_key: String,
    account_status: AccountStatus,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AccountStatus {
    #[serde(alias = "enabled")]
    On,
    #[serde(other)]
    Off,
}

impl From<AccountStatus> for StatusType {
    fn from(status: AccountStatus) -> Self {
        match status {
            AccountStatus::On => Self::Active,
            AccountStatus::Off => Self::Inactive,
        }
    }
}

impl Rustfs {
    // --- [REQUESTS]

    async fn read<T: DeserializeOwned>(&self, operation: &'static str, path: &str, query: &[(&str, &str)]) -> Result<Option<T>, ProviderError> {
        let Self(storage) = self;
        let request = storage.s3.get_object().bucket(ROOT).key(format!("admin/v3/{path}")).customize().map_request(admin_request(Method::GET, query));
        let Some(answer) = storage.read(operation, request.send()).await? else { return Ok(None) };
        let body = answer.body.collect().await.map_err(ProviderError::sdk(storage.provider, operation))?;
        parse(&body.into_bytes()).map(Some).map_err(ProviderError::sdk(storage.provider, operation))
    }

    async fn write(&self, operation: &'static str, method: Method, path: &str, query: &[(&str, &str)], body: Option<Value>) -> Result<(), ProviderError> {
        let Self(storage) = self;
        let body = body.map_or_default(|body| body.to_string().into_bytes());
        let request = storage.s3.put_object().bucket(ROOT).key(format!("admin/v3/{path}")).body(body.into()).customize().map_request(admin_request(method, query));
        storage.write(operation, request.config_override(Builder::new().retry_classifier(SafeMutationRetries)).send()).await
    }

    // --- [POLICIES]

    async fn attach(&self, policy: &str, user: &str) -> Result<(), ProviderError> {
        self.write("attach the user's policy", Method::PUT, "set-user-or-group-policy", &[("policyName", policy), ("userOrGroup", user), ("isGroup", "false")], None).await
    }

    async fn delete_unused_policy(&self, name: &str) -> Result<(), ProviderError> {
        let entities = self.read::<PolicyEntities>("read who else has the user's policy", "idp/builtin/policy-entities", &[("policy", name)]).await?;
        let is_used = entities.is_some_and(|entities| entities.policy_mappings.iter().any(|PolicyMapping { users, groups }| !users.is_empty() || !groups.is_empty()));
        if is_used { Ok(()) } else { present(self.write("delete the user's policy", Method::DELETE, "remove-canned-policy", &[("name", name)], None).await).map(drop) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn admin_request(method: Method, query: &[(&str, &str)]) -> impl Fn(HttpRequest) -> Result<HttpRequest, HttpError> + use<> {
    let query = Serializer::new(String::new()).extend_pairs(query).finish();
    move |mut request| {
        request.set_method(method.as_str())?;
        request.headers_mut().remove("content-length");
        let path = request.uri().split_once('?').map_or(request.uri(), |(path, _)| path);
        let uri = if query.is_empty() { path.to_owned() } else { format!("{path}?{query}") };
        request.set_uri(uri)?;
        Ok(request)
    }
}

#[async_trait]
impl Users for Rustfs {
    async fn find(&self, name: &str) -> Result<Option<User>, ProviderError> {
        let (user, canned) = ([("accessKey", name)], [("name", name)]);
        let info = self.read::<UserInfo>("read the user", "user-info", &user);
        let policy = self.read::<CannedPolicy>("read the user's policy", "info-canned-policy", &canned);
        let (info, policy, keys) = join3(info, policy, self.keys(name)).await;
        let (info, policy, keys) = (info?, policy?, keys?);
        Ok(info.map(|UserInfo { policy_name }| User { keys, policy: policy.filter(|_| policy_name.as_deref() == Some(name)).map(|document| document.policy) }))
    }

    async fn keys(&self, name: &str) -> Result<BTreeMap<String, StatusType>, ProviderError> {
        let ServiceAccounts { accounts } = self.read("list the user's access keys", "list-service-accounts", &[("user", name)]).await?.unwrap_or_default();
        Ok(accounts.into_iter().map(|ServiceAccount { access_key, account_status }| (access_key, account_status.into())).collect())
    }

    async fn create(&self, name: &str) -> Result<(), ProviderError> {
        let secret = Uuid::new_v4().simple().to_string();
        self.write("create the user", Method::PUT, "add-user", &[("accessKey", name)], Some(json!({ "secretKey": secret, "status": "enabled" }))).await
    }

    async fn put_policy(&self, name: &str, policy: &Value) -> Result<(), ProviderError> {
        self.write("write the user's policy", Method::PUT, "add-canned-policy", &[("name", name)], Some(policy.clone())).await?;
        self.attach(name, name).await
    }

    async fn create_key(&self, name: &str, AccessKey { id, secret, .. }: AccessKey<'_>) -> Result<(), ProviderError> {
        self.write("create the access key", Method::PUT, "add-service-accounts", &[], Some(json!({ "targetUser": name, "accessKey": id, "secretKey": secret }))).await
    }

    async fn activate_key(&self, _: &str, id: &str) -> Result<(), ProviderError> {
        self.write("activate the access key", Method::POST, "update-service-account", &[("accessKey", id)], Some(json!({ "newStatus": "on" }))).await
    }

    async fn delete_key(&self, _: &str, id: &str) -> Result<(), ProviderError> {
        present(self.write("delete the access key", Method::DELETE, "delete-service-accounts", &[("accessKey", id)], None).await).map(drop)
    }

    async fn delete(&self, name: &str) -> Result<(), ProviderError> {
        self.attach("", name).await?;
        self.delete_unused_policy(name).await?;
        present(self.write("delete the user", Method::DELETE, "remove-user", &[("accessKey", name)], None).await).map(drop)
    }
}
