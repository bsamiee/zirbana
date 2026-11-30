use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::{StreamExt as _, future, stream};
use itertools::{EitherOrBoth, Itertools as _};
use jiff::Timestamp;
use md5::{Digest as _, Md5};
use nonempty_collections::NEVec;
use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, StatusCode};
use rusty_s3::{Bucket, Credentials, Method, S3Action, UrlStyle, signing};
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use url::{Url, form_urlencoded};
use validated::Validated;
use zirbana_document::seaweedfs::REGION;
use zirbana_document::{Generated, Member, ports};

use crate::procedure::TIMEOUT;
use crate::{Call, Instance, SharesError, Wanted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
pub enum Status {
    Active,
    Inactive,
}

#[derive(Debug, Deserialize)]
enum Code {
    NoSuchEntity,
    #[serde(other)]
    Other,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const EXPIRES: Duration = Duration::from_secs(60);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Kept<'kept> {
    pub spelling: &'kept str,
    pub key: &'kept str,
    pub lock: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub bucket: bool,
    pub user: Option<Identity>,
}

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, Status>,
    pub policy: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
pub enum Action {
    CreateBucket { bucket: String },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    UpdateAccessKey { user: String, key: String, status: Status },
    PutUserPolicy { user: String, policy: Value },
}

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

impl From<&Answer> for SharesError {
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
    client: Client,
    endpoint: Url,
    admin: Credentials,
}

impl Server {
    // --- [REACHED]

    fn reached(instance: &Instance<'_>) -> Validated<Self, SharesError> {
        const PORT: NonZero<u16> = {
            let [port] = *ports(Member::Seaweedfs).as_array().unwrap();
            port
        };
        #[expect(clippy::expect_used, reason = "`http://127.0.0.1:<port>/` is an absolute URL for every port number")]
        let located = instance.port(PORT).map(|port| Url::parse(&format!("http://{}:{port}/", Ipv4Addr::LOCALHOST)).expect("a loopback URL"));
        let word = |generated| Validated::from(instance.secret(generated));
        let built = Client::builder().connect_timeout(TIMEOUT).read_timeout(TIMEOUT).redirect(Policy::none()).no_proxy().build();
        let client = Validated::from(built.map_err(|source| SharesError::Request { call: Call::Probe { port: PORT }, source }));
        Validated::from(located).map4(word(Generated::AccessKeyId), word(Generated::SecretAccessKey), client, |endpoint, key, secret, client| Self {
            client,
            endpoint,
            admin: Credentials::new(key.expose_secret(), secret.expose_secret()),
        })
    }

    fn bucket(&self, share: &str) -> Result<Bucket, SharesError> {
        Bucket::new(self.endpoint.clone(), UrlStyle::Path, share.to_owned(), REGION).map_err(|source| SharesError::Bucket { share: share.to_owned(), source })
    }

    // --- [SENT]

    async fn sent(&self, call: Call, request: RequestBuilder) -> Result<Answer, SharesError> {
        let failed = |source: reqwest::Error| match (source.is_builder(), source.is_timeout()) {
            (true, _) => SharesError::Request { call: call.clone(), source },
            (false, true) => SharesError::Stalled { call: call.clone(), within: TIMEOUT },
            (false, false) => SharesError::Sent { call: call.clone(), source },
        };
        let answer = request.send().await.map_err(failed)?;
        let status = answer.status();
        let body = answer.bytes().await.map_err(failed)?;
        Ok(Answer { call, status, body: String::from_utf8_lossy(&body).into_owned() })
    }

    fn signed<'action, A>(&self, action: &A, body: String) -> RequestBuilder
    where A: S3Action<'action> {
        let method = match A::METHOD {
            Method::Head => reqwest::Method::HEAD,
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        self.client.request(method, action.sign(EXPIRES)).body(body)
    }

    async fn iam<V>(&self, action: &'static str, share: &str, parameters: &[(&str, V)]) -> Result<Answer, SharesError>
    where V: AsRef<str> {
        const VERSION: &str = "2010-05-08";
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs([("Action", action), ("Version", VERSION)]).extend_pairs(parameters).finish();
        let digest = STANDARD.encode(Md5::digest(body.as_bytes()));
        let headers = [("content-md5", digest.as_str()), ("content-type", "application/x-www-form-urlencoded")];
        let (key, secret) = (self.admin.key(), self.admin.secret());
        let url = signing::sign(&Timestamp::now(), Method::Post, self.endpoint.clone(), key, secret, None, REGION, EXPIRES.as_secs(), iter::empty(), headers.into_iter());
        let call = Call::Seaweedfs { action, share: share.to_owned() };
        let request = headers.iter().fold(self.client.post(url), |request, &(name, value)| request.header(name, value));
        self.sent(call, request.body(body)).await
    }

    // --- [OBSERVED]

    async fn observed(&self, share: &str) -> Validated<(String, Objects), SharesError> {
        let found = async || -> Result<bool, SharesError> {
            let bucket = self.bucket(share)?;
            let call = Call::Seaweedfs { action: "HeadBucket", share: share.to_owned() };
            let request = self.signed(&bucket.head_bucket(Some(&self.admin)), String::new());
            let head = self.sent(call, request).await?;
            match head.status {
                status if status.is_success() => Ok(true),
                StatusCode::NOT_FOUND => Ok(false),
                _ => Err(SharesError::from(&head)),
            }
        };
        let (bucket, user) = future::join(found(), self.user(share)).await;
        Validated::from(bucket).map2(user.map_or_else(Validated::Fail, Validated::Good), |bucket, user| (share.to_owned(), Objects { bucket, user }))
    }

    async fn user(&self, share: &str) -> Result<Option<Identity>, NEVec<SharesError>> {
        fn read<T>(answer: &Answer) -> Result<Option<T>, SharesError>
        where T: DeserializeOwned {
            let unparsed = |source| SharesError::Unparsed { call: answer.call.clone(), source: Box::new(source) };
            match answer.status {
                status if status.is_success() => quick_xml::de::from_str(&answer.body).map(Some).map_err(unparsed),
                StatusCode::NOT_FOUND => match quick_xml::de::from_str::<Refused>(&answer.body).map_err(unparsed)? {
                    Refused { error: Coded { code: Code::NoSuchEntity } } => Ok(None),
                    Refused { error: Coded { code: Code::Other } } => Err(SharesError::from(answer)),
                },
                _ => Err(SharesError::from(answer)),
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
            decoded.transpose().map_err(|source| SharesError::Undecoded { call: answer.call, source })
        });
        Validated::from(keys).map2(Validated::from(policy), |keys, policy| Some(Identity { keys, policy })).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn policy(bucket: &str, lock: bool) -> Value {
    let actions: &[&str] =
        if lock { &["s3:GetObject", "s3:PutObject", "s3:ListBucket"] } else { &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"] };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

#[must_use]
pub fn actions(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Vec<Action> {
    let retired = |user: &str, identity: &Identity, kept: Option<&str>| {
        let active = identity.keys.iter().filter(move |&(key, status)| match status {
            Status::Active => Some(key.as_str()) != kept,
            Status::Inactive => false,
        });
        active.map(move |(key, _)| Action::UpdateAccessKey { user: user.to_owned(), key: key.clone(), status: Status::Inactive }).collect::<Vec<_>>()
    };
    let made = |user: &str, key: &str, lock: bool, seen: &Objects| {
        let (identity, stated) = (seen.user.as_ref(), policy(user, lock));
        let bucket = (!seen.bucket).then(move || Action::CreateBucket { bucket: user.to_owned() });
        let putting = Action::PutUserPolicy { user: user.to_owned(), policy: stated.clone() };
        let created = identity.is_none().then(|| [Action::CreateUser { user: user.to_owned() }, Action::CreateAccessKey { user: user.to_owned() }, putting.clone()]);
        let keyed = match identity.map(move |held| held.keys.get(key)) {
            Some(None) => Some(Action::CreateAccessKey { user: user.to_owned() }),
            Some(Some(Status::Inactive)) => Some(Action::UpdateAccessKey { user: user.to_owned(), key: key.to_owned(), status: Status::Active }),
            Some(Some(Status::Active)) | None => None,
        };
        let policed = identity.filter(|held| held.policy.as_ref() != Some(&stated)).map(|_| putting);
        let others = identity.into_iter().flat_map(move |held| retired(user, held, Some(key)));
        iter::chain(bucket, created.into_iter().flatten()).chain(keyed).chain(policed).chain(others).collect::<Vec<_>>()
    };
    let asked = wanted.iter().map(|share| (share.spelling, (share.key, share.lock))).collect::<BTreeMap<_, _>>();
    let nothing = Objects::default();
    let joined = asked.into_iter().merge_join_by(observed, |&(spelling, _), &(held, _)| spelling.cmp(held.as_str()));
    let changes = joined.flat_map(|pair| match pair {
        EitherOrBoth::Left((spelling, (key, lock))) => made(spelling, key, lock, &nothing),
        EitherOrBoth::Both((spelling, (key, lock)), (_, seen)) => made(spelling, key, lock, seen),
        EitherOrBoth::Right((spelling, seen)) => seen.user.iter().flat_map(move |held| retired(spelling.as_str(), held, None)).collect(),
    });
    changes.collect()
}

pub async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Action>, NEVec<SharesError>> {
    let keys = wanted.iter().map(|share| instance.kept(share.spelling, Generated::AccessKeyId).map(|key| Kept { spelling: share.spelling, key: key.expose_secret(), lock: share.lock }));
    let (server, kept) = Server::reached(instance).map2(keys.collect::<Validated<Vec<_>, _>>(), |server, kept| (server, kept)).ok()?;
    let observed = stream::iter(instance.spellings(wanted)).map(|share| server.observed(share)).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    Ok(actions(&kept, &observed.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?))
}

pub async fn carried(instance: &Instance<'_>, steps: &[Action]) -> Result<(), NEVec<SharesError>> {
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
                let request = server.signed(&create, create.body());
                server.sent(call, request).await?
            }
            Prepared::Iam { action, user, form } => server.iam(action, user, &form).await?,
        };
        if !answer.status.is_success() {
            return Err(SharesError::from(&answer).into());
        }
    }
    Ok(())
}
