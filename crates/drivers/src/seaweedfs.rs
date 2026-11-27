use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiff::Timestamp;
use md5::{Digest as _, Md5};
use rusty_s3::{Bucket, Credentials, Method, S3Action as _, UrlStyle, signing};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use url::{Url, form_urlencoded};
use zirbana_planner::share::{Call, Identity, Objects, policy};
use zirbana_store::{Instance, Share};
use zirbana_types::Generated;

use crate::procedure::ShareError;

#[derive(Debug, Clone, Copy)]
pub struct Address<'address> {
    pub port: u16,
    pub key: &'address SecretString,
    pub secret: &'address SecretString,
}

const REGION: &str = "us-east-1";

const EXPIRES: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Answer {
    status: StatusCode,
    body: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Refused {
    error: Coded,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Coded {
    code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    list_access_keys_result: ListedKeys,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ListedKeys {
    access_key_metadata: Members,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Members {
    member: Vec<Metadata>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Metadata {
    access_key_id: String,
    status: Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum Status {
    Active,
    Inactive,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Policed {
    get_user_policy_result: PolicyResult,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PolicyResult {
    policy_document: String,
}

struct Port {
    client: Client<HttpConnector, String>,
    endpoint: Url,
    admin: Credentials,
}

impl Port {
    fn new(address: &Address<'_>) -> Result<Self, ShareError> {
        let endpoint = Url::parse(&format!("http://127.0.0.1:{}/", address.port))?;
        let admin = Credentials::new(address.key.expose_secret(), address.secret.expose_secret());
        Ok(Self { client: Client::builder(TokioExecutor::new()).build_http(), endpoint, admin })
    }

    fn bucket(&self, share: &str) -> Result<Bucket, ShareError> {
        Bucket::new(self.endpoint.clone(), UrlStyle::Path, share.to_owned(), REGION).map_err(|source| ShareError::Bucket { share: share.to_owned(), source })
    }

    async fn sent(&self, (call, share): (&'static str, &str), method: Method, url: &Url, headers: &[(&str, &str)], body: String) -> Result<Answer, ShareError> {
        let request = headers.iter().fold(Request::builder().method(method.to_str()).uri(url.as_str()), |request, &(name, value)| request.header(name, value));
        let request = request.body(body)?;
        let answer = self.client.request(request).await.map_err(|source| ShareError::Sent { call, share: share.to_owned(), source })?;
        let status = answer.status();
        let bytes = answer.into_body().collect().await.map_err(|source| ShareError::Read { call, share: share.to_owned(), source })?.to_bytes();
        Ok(Answer { status, body: String::from_utf8_lossy(&bytes).into_owned() })
    }

    async fn iam(&self, action: &'static str, share: &str, parameters: &[(&str, &str)]) -> Result<Answer, ShareError> {
        const VERSION: &str = "2010-05-08";
        let pairs = iter::chain([("Action", action), ("Version", VERSION)], parameters.iter().copied());
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
        let digest = STANDARD.encode(Md5::digest(body.as_bytes()));
        let headers = [("content-md5", digest.as_str()), ("content-type", "application/x-www-form-urlencoded")];
        let (key, secret) = (self.admin.key(), self.admin.secret());
        let url = signing::sign(&Timestamp::now(), Method::Post, self.endpoint.clone(), key, secret, None, REGION, EXPIRES.as_secs(), [].into_iter(), headers.iter().copied());
        self.sent((action, share), Method::Post, &url, &headers, body).await
    }

    async fn read(&self, action: &'static str, share: &str, parameters: &[(&str, &str)]) -> Result<Option<String>, ShareError> {
        let answer = self.iam(action, share, parameters).await?;
        match answer.status {
            status if status.is_success() => Ok(Some(answer.body)),
            StatusCode::NOT_FOUND => match quick_xml::de::from_str::<Refused>(&answer.body) {
                Ok(Refused { error: Coded { code } }) if code == "NoSuchEntity" => Ok(None),
                Ok(Refused { error: _ }) => Err(ShareError::Answered { call: action, share: share.to_owned(), status: answer.status, body: answer.body }),
                Err(source) => Err(ShareError::Reply { call: action, share: share.to_owned(), source }),
            },
            status => Err(ShareError::Answered { call: action, share: share.to_owned(), status, body: answer.body }),
        }
    }
}

fn succeeded(answer: Answer, call: &'static str, share: &str) -> Result<String, ShareError> {
    let Answer { status, body } = answer;
    if status.is_success() { Ok(body) } else { Err(ShareError::Answered { call, share: share.to_owned(), status, body }) }
}

pub fn kept<'held>(held: &'held Instance, share: &str, word: Generated) -> Result<&'held SecretString, ShareError> {
    let found = match (held.shares.get(share), word) {
        (Some(Share::Key { id, secret: _ }), Generated::AccessKeyId) => Some(id),
        (Some(Share::Key { id: _, secret }), Generated::SecretAccessKey) => Some(secret),
        (Some(Share::Key { id: _, secret: _ }), Generated::Password | Generated::KeyEncryptionKey)
        | (
            Some(Share::Login { password: _ } | Share::Migrated { password: _, migrator: _ }) | None,
            Generated::Password | Generated::AccessKeyId | Generated::SecretAccessKey | Generated::KeyEncryptionKey,
        ) => None,
    };
    found.ok_or_else(|| ShareError::Keyless { share: share.to_owned(), word })
}

pub async fn observed<'share>(address: &Address<'_>, shares: impl IntoIterator<Item = &'share str>) -> Result<BTreeMap<String, Objects>, ShareError> {
    async fn identity(port: &Port, share: &str) -> Result<Identity, ShareError> {
        let reply = |call| move |source| ShareError::Reply { call, share: share.to_owned(), source };
        let listed = succeeded(port.iam("ListAccessKeys", share, &[("UserName", share)]).await?, "ListAccessKeys", share)?;
        let keys = quick_xml::de::from_str::<Listed>(&listed).map_err(reply("ListAccessKeys"))?.list_access_keys_result.access_key_metadata.member;
        let keys = keys.into_iter().map(|metadata| (metadata.access_key_id, metadata.status == Status::Active)).collect();
        let answer = port.read("GetUserPolicy", share, &[("UserName", share), ("PolicyName", share)]).await?;
        let document = answer.map(|text| quick_xml::de::from_str::<Policed>(&text).map_err(reply("GetUserPolicy"))).transpose()?;
        let decoded = document.map(|read| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&read.get_user_policy_result.policy_document)));
        let policy = decoded.transpose().map_err(|source| ShareError::Policy { share: share.to_owned(), source })?;
        Ok(Identity { keys, policy })
    }
    let port = Port::new(address)?;
    let mut observed = BTreeMap::new();
    for share in shares {
        let bucket = port.bucket(share)?;
        let url = bucket.head_bucket(Some(&port.admin)).sign(EXPIRES);
        let head = port.sent(("HeadBucket", share), Method::Head, &url, &[], String::new()).await?;
        let found = match head.status {
            status if status.is_success() => true,
            StatusCode::NOT_FOUND => false,
            status => return Err(ShareError::Answered { call: "HeadBucket", share: share.to_owned(), status, body: head.body }),
        };
        let user = if port.read("GetUser", share, &[("UserName", share)]).await?.is_some() { Some(identity(&port, share).await?) } else { None };
        observed.insert(share.to_owned(), Objects { bucket: found, user });
    }
    Ok(observed)
}

pub async fn created(address: &Address<'_>, calls: &[Call], held: &Instance) -> Result<(), ShareError> {
    let port = Port::new(address)?;
    for call in calls {
        let (name, share, answer) = match call {
            Call::CreateBucket { bucket } => {
                let action = port.bucket(bucket)?.create_bucket(&port.admin).sign(EXPIRES);
                ("CreateBucket", bucket, port.sent(("CreateBucket", bucket), Method::Put, &action, &[], String::new()).await?)
            }
            Call::CreateUser { user } => ("CreateUser", user, port.iam("CreateUser", user, &[("UserName", user)]).await?),
            Call::CreateAccessKey { user } => {
                let (key, secret) = (kept(held, user, Generated::AccessKeyId)?, kept(held, user, Generated::SecretAccessKey)?);
                let parameters = [("UserName", user.as_str()), ("AccessKeyId", key.expose_secret()), ("SecretAccessKey", secret.expose_secret())];
                ("CreateAccessKey", user, port.iam("CreateAccessKey", user, &parameters).await?)
            }
            Call::Enable { user, key } => ("UpdateAccessKey", user, port.iam("UpdateAccessKey", user, &[("UserName", user), ("AccessKeyId", key), ("Status", "Active")]).await?),
            Call::Retire { user, key } => ("UpdateAccessKey", user, port.iam("UpdateAccessKey", user, &[("UserName", user), ("AccessKeyId", key), ("Status", "Inactive")]).await?),
            Call::PutUserPolicy { user } => {
                let document = policy(user).to_string();
                ("PutUserPolicy", user, port.iam("PutUserPolicy", user, &[("UserName", user), ("PolicyName", user), ("PolicyDocument", &document)]).await?)
            }
        };
        succeeded(answer, name, share)?;
    }
    Ok(())
}
