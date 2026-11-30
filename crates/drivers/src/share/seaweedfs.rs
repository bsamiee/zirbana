use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::{StreamExt as _, future, stream};
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiff::Timestamp;
use md5::{Digest as _, Md5};
use nonempty_collections::NEVec;
use rusty_s3::{Bucket, Credentials, Method, S3Action, UrlStyle, signing};
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use url::{Url, form_urlencoded};
use validated::Validated;
use zirbana_document::seaweedfs::REGION;
use zirbana_document::{Generated, Member, ports};
use zirbana_planner::share::{Action, Identity, Kept, Objects, Status, Wanted, actions};
use zirbana_store::requested;

use super::{Instance, TIMEOUT};
use crate::{Call, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
enum Code {
    NoSuchEntity,
    #[serde(other)]
    Other,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const EXPIRES: Duration = Duration::from_secs(60);

// --- [MODELS] --------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Refused {
    error: Coded,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Coded {
    code: Code,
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

#[derive(Debug)]
struct Answer {
    call: Call,
    status: StatusCode,
    body: String,
}

impl From<&Answer> for DriverError {
    fn from(value: &Answer) -> Self { Self::Answered { call: value.call.clone(), status: value.status, body: value.body.clone() } }
}

// --- [CALLS]

#[derive(Debug)]
enum Prepared<'call> {
    Bucket { action: &'static str, bucket: &'call str },
    Iam { action: &'static str, user: &'call str, form: Vec<(&'static str, Cow<'call, str>)> },
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Server {
    client: Client<HttpConnector, String>,
    endpoint: Url,
    admin: Credentials,
}

impl Server {
    // --- [REACHED]

    fn reached(instance: &Instance<'_>) -> Validated<Self, DriverError> {
        const PORT: NonZero<u16> = {
            let [port] = *ports(Member::Seaweedfs).as_array().unwrap();
            port
        };
        #[expect(clippy::expect_used, reason = "`http://127.0.0.1:<port>/` is an absolute URL for every port number")]
        let located = instance.port(PORT).map(|port| Url::parse(&format!("http://{}:{port}/", Ipv4Addr::LOCALHOST)).expect("a loopback URL"));
        let word = |generated| Validated::from(instance.secret(generated));
        Validated::from(located).map3(word(Generated::AccessKeyId), word(Generated::SecretAccessKey), |endpoint, key, secret| Self {
            client: Client::builder(TokioExecutor::new()).build_http(),
            endpoint,
            admin: Credentials::new(key.expose_secret(), secret.expose_secret()),
        })
    }

    fn bucket(&self, share: &str) -> Result<Bucket, DriverError> {
        Bucket::new(self.endpoint.clone(), UrlStyle::Path, share.to_owned(), REGION).map_err(|source| DriverError::Bucket { share: share.to_owned(), source })
    }

    // --- [SENT]

    async fn sent(&self, call: Call, request: Request<String>) -> Result<Answer, DriverError> {
        let answer = requested(&self.client, TIMEOUT, request).await.map_err(|source| DriverError::Sent { call: call.clone(), source })?;
        Ok(Answer { call, status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })
    }

    async fn iam<V>(&self, action: &'static str, share: &str, parameters: &[(&str, V)]) -> Result<Answer, DriverError>
    where V: AsRef<str> {
        const VERSION: &str = "2010-05-08";
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs([("Action", action), ("Version", VERSION)]).extend_pairs(parameters).finish();
        let digest = STANDARD.encode(Md5::digest(body.as_bytes()));
        let headers = [("content-md5", digest.as_str()), ("content-type", "application/x-www-form-urlencoded")];
        let (key, secret) = (self.admin.key(), self.admin.secret());
        let url = signing::sign(&Timestamp::now(), Method::Post, self.endpoint.clone(), key, secret, None, REGION, EXPIRES.as_secs(), iter::empty(), headers.into_iter());
        let call = Call::Seaweedfs { action, share: share.to_owned() };
        let request = headers.iter().fold(Request::post(url.as_str()), |request, &(name, value)| request.header(name, value));
        let request = request.body(body).map_err(|source| DriverError::Request { call: call.clone(), source })?;
        self.sent(call, request).await
    }

    // --- [OBSERVED]

    async fn observed(&self, share: &str) -> Validated<(String, Objects), DriverError> {
        let found = async || -> Result<bool, DriverError> {
            let bucket = self.bucket(share)?;
            let call = Call::Seaweedfs { action: "HeadBucket", share: share.to_owned() };
            let request = signed(&bucket.head_bucket(Some(&self.admin)), &call, String::new())?;
            let head = self.sent(call, request).await?;
            match head.status {
                status if status.is_success() => Ok(true),
                StatusCode::NOT_FOUND => Ok(false),
                _ => Err(DriverError::from(&head)),
            }
        };
        let (bucket, user) = future::join(found(), self.user(share)).await;
        Validated::from(bucket).map2(user.map_or_else(Validated::Fail, Validated::Good), |bucket, user| (share.to_owned(), Objects { bucket, user }))
    }

    async fn user(&self, share: &str) -> Result<Option<Identity>, NEVec<DriverError>> {
        fn read<T>(answer: &Answer) -> Result<Option<T>, DriverError>
        where T: DeserializeOwned {
            let unparsed = |source| DriverError::Unparsed { call: answer.call.clone(), source: Box::new(source) };
            match answer.status {
                status if status.is_success() => quick_xml::de::from_str(&answer.body).map(Some).map_err(unparsed),
                StatusCode::NOT_FOUND => match quick_xml::de::from_str::<Refused>(&answer.body).map_err(unparsed)? {
                    Refused { error: Coded { code: Code::NoSuchEntity } } => Ok(None),
                    Refused { error: Coded { code: Code::Other } } => Err(DriverError::from(answer)),
                },
                _ => Err(DriverError::from(answer)),
            }
        }
        let (named, policed) = ([("UserName", share)], [("UserName", share), ("PolicyName", share)]);
        let Some(IgnoredAny) = self.iam("GetUser", share, &named).await.and_then(|answer| read::<IgnoredAny>(&answer))? else { return Ok(None) };
        let (listed, documented) = future::join(self.iam("ListAccessKeys", share, &named), self.iam("GetUserPolicy", share, &policed)).await;
        let members = listed.and_then(|answer| read::<Listed>(&answer)).map(|found| found.into_iter().flat_map(|held| held.list_access_keys_result.access_key_metadata.member));
        let keys = members.map(|each| each.map(|Metadata { access_key_id, status }| (access_key_id, status)).collect::<BTreeMap<_, _>>());
        let policy = documented.and_then(|answer| {
            let document = read::<Policed>(&answer)?.map(|found| found.get_user_policy_result.policy_document);
            let decoded = document.map(|text| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&text)));
            decoded.transpose().map_err(|source| DriverError::Undecoded { call: answer.call, source })
        });
        Validated::from(keys).map2(Validated::from(policy), |keys, policy| Some(Identity { keys, policy })).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn signed<'action, A>(action: &A, call: &Call, body: String) -> Result<Request<String>, DriverError>
where A: S3Action<'action> {
    Request::builder().method(A::METHOD.to_str()).uri(action.sign(EXPIRES).as_str()).body(body).map_err(|source| DriverError::Request { call: call.clone(), source })
}

pub(super) async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Action>, NEVec<DriverError>> {
    let keys = wanted.iter().map(|share| instance.kept(share.spelling, Generated::AccessKeyId).map(|key| Kept { spelling: share.spelling, key: key.expose_secret(), lock: share.lock }));
    let (server, kept) = Server::reached(instance).map2(keys.collect::<Validated<Vec<_>, _>>(), |server, kept| (server, kept)).ok()?;
    let observed = stream::iter(instance.spellings(wanted)).map(|share| server.observed(share)).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    Ok(actions(&kept, &observed.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?))
}

pub(super) async fn carried(instance: &Instance<'_>, steps: &[Action]) -> Result<(), NEVec<DriverError>> {
    let prepared = steps.iter().map(|step| {
        let action = <&'static str>::from(step);
        let iam = match step {
            Action::CreateBucket { bucket } => return Validated::Good(Prepared::Bucket { action, bucket }),
            Action::CreateUser { user } => Validated::Good((user, vec![("UserName", user.into())])),
            Action::CreateAccessKey { user } => {
                let kept = |word| Validated::from(instance.kept(user, word));
                kept(Generated::AccessKeyId).map2(kept(Generated::SecretAccessKey), |id, secret| {
                    (user, vec![("UserName", user.into()), ("AccessKeyId", id.expose_secret().into()), ("SecretAccessKey", secret.expose_secret().into())])
                })
            }
            Action::UpdateAccessKey { user, key, status } => Validated::Good((user, vec![("UserName", user.into()), ("AccessKeyId", key.into()), ("Status", status.to_string().into())])),
            Action::PutUserPolicy { user, policy } => Validated::Good((user, vec![("UserName", user.into()), ("PolicyName", user.into()), ("PolicyDocument", policy.to_string().into())])),
        };
        iam.map(|(user, form)| Prepared::Iam { action, user, form })
    });
    let (server, ready) = Server::reached(instance).map2(prepared.collect::<Validated<Vec<_>, _>>(), |server, held| (server, held)).ok()?;
    for order in ready {
        let answer = match order {
            Prepared::Bucket { action, bucket } => {
                let made = server.bucket(bucket)?;
                let create = made.create_bucket(&server.admin);
                let call = Call::Seaweedfs { action, share: bucket.to_owned() };
                let request = signed(&create, &call, create.body())?;
                server.sent(call, request).await?
            }
            Prepared::Iam { action, user, form } => server.iam(action, user, &form).await?,
        };
        if !answer.status.is_success() {
            return Err(DriverError::from(&answer).into());
        }
    }
    Ok(())
}
