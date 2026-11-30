use core::str::FromStr;
use core::time::Duration;
use std::io;

use age::x25519::Identity;
use hmac_sha256::Hash;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_LENGTH, ETAG, HeaderValue, IF_MATCH, IF_NONE_MATCH, ToStrError};
use hyper::{Request, Response, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use jiff::Timestamp;
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, BucketError, Credentials, Method, S3Action, UrlStyle};
use secrecy::{ExposeSecret as _, SecretString};
use semver::Version;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_document::{Kind, Name, Refusal, Rule, read};
use zirbana_providers::cloudflare;

use crate::{Exchange, StoreError, Stored, client, requested};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ACCOUNT: &str = "account";

const SILENCE: Duration = Duration::from_secs(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Unit {
    #[display("{ACCOUNT}")]
    Account,
    #[display("{}/{_0}", Kind::Machine)]
    Machine(Name),
    #[display("{}/{_0}", Kind::Environment)]
    Environment(Name),
    #[display("{}/{_0}", Kind::App)]
    App(Name),
}

impl FromStr for Unit {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> {
        let refused = Refusal::Value { rule: Rule::Unit, found: text.to_owned() };
        match text.split_once('/').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            None if text == ACCOUNT => Ok(Self::Account),
            Some((Ok(Kind::Machine), name)) => Name::try_new(name).map(Self::Machine),
            Some((Ok(Kind::Environment), name)) => Name::try_new(name).map(Self::Environment),
            Some((Ok(Kind::App), name)) => Name::try_new(name).map(Self::App),
            Some((Ok(Kind::Container | Kind::Daemon | Kind::Instance) | Err(_), _)) | None => Err(refused),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    State,
    Credentials,
    Lock,
    History(Timestamp),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub engine: Version,
    pub command: String,
    pub started: Timestamp,
}

#[derive(Debug)]
#[must_use]
pub struct Lock {
    unit: Unit,
    tag: String,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    backend: Name,
    bucket: Bucket,
    key: Credentials,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &Unit, kept: Kept) -> String {
    match kept {
        Kept::State => format!("{backend}/{unit}/state.age"),
        Kept::Credentials => format!("{backend}/{unit}/credentials.age"),
        Kept::Lock => format!("{backend}/{unit}/lock"),
        Kept::History(at) => format!("{backend}/history/{unit}/{}.age", at.strftime("%Y%m%dT%H%M%SZ")),
    }
}

#[must_use]
pub fn bucket(backend: &Name) -> String { format!("{backend}-state") }

pub fn reached(backend: Name, bucket: Bucket, key: Credentials) -> io::Result<Store> { Ok(Store { backend, bucket, key, client: client()? }) }

pub async fn r2(backend: Name, token: &SecretString) -> Result<Store, StoreError> {
    #[derive(Deserialize)]
    struct Answer<T> {
        result: Option<T>,
        #[serde(default)]
        errors: Vec<Problem>,
    }
    #[derive(Deserialize)]
    struct Problem {
        message: String,
    }
    #[derive(Deserialize)]
    struct Identified {
        id: String,
    }
    async fn called<T>(client: &Client<HttpsConnector<HttpConnector>, Full<Bytes>>, bearer: &HeaderValue, path: &str) -> Result<(StatusCode, Result<T, StoreError>), StoreError>
    where T: DeserializeOwned {
        let failed = |source| StoreError::Called { call: path.to_owned(), source };
        let request = Request::get(format!("{}{path}", cloudflare::API)).header(AUTHORIZATION, bearer).body(Full::default());
        let request = request.map_err(|source| failed(Exchange::Request(source)))?;
        let answer = requested(client, SILENCE, request).await.map_err(failed)?;
        let status = answer.status();
        let refused = |reasons| StoreError::Cloudflare { call: path.to_owned(), status, reasons };
        let answered = match (status, read::<Answer<T>>(answer.body())) {
            (StatusCode::OK, Ok(Answer { result: Some(result), errors: _ })) => Ok(result),
            (_, Ok(Answer { result: _, errors })) => Err(refused(errors.into_iter().map(|problem| problem.message).collect())),
            (StatusCode::OK, Err(source)) => return Err(StoreError::Undecoded { call: path.to_owned(), source }),
            (_, Err(serde_path_to_error::Error { .. })) => Err(refused(vec![String::from_utf8_lossy(answer.body()).into_owned()])),
        };
        Ok((status, answered))
    }
    let client = client()?;
    let mut bearer = HeaderValue::try_from(format!("Bearer {}", token.expose_secret())).map_err(StoreError::Token)?;
    bearer.set_sensitive(true);
    let (_, accounts) = called::<Vec<Identified>>(&client, &bearer, "/accounts").await?;
    let [account] = <[_; 1]>::try_from(accounts?).map_err(|accounts| StoreError::Accounts { count: accounts.len() })?;
    let verified: Identified = match called(&client, &bearer, "/user/tokens/verify").await? {
        (StatusCode::UNAUTHORIZED, _) => called(&client, &bearer, &format!("/accounts/{}/tokens/verify", account.id)).await?.1?,
        (_, user) => user?,
    };
    let name = bucket(&backend);
    let state = cloudflare::endpoint(&account.id)
        .parse()
        .map_err(BucketError::from)
        .and_then(|endpoint| Bucket::new(endpoint, UrlStyle::Path, name.clone(), cloudflare::REGION))
        .map_err(|source| StoreError::Bucket { bucket: name, source })?;
    let secret = hex::encode(Hash::hash(token.expose_secret().as_bytes()));
    Ok(Store { backend, bucket: state, key: Credentials::new(verified.id, secret), client })
}

async fn sent<'action, A>(store: &Store, object: &str, mut action: A, headers: &[(&'action str, &'action str)], body: Bytes) -> Result<Response<Bytes>, StoreError>
where A: S3Action<'action> {
    const SKEW: Duration = Duration::from_mins(15);
    let (bucket, method) = (store.bucket.name(), A::METHOD.to_str());
    let failed = |source| StoreError::Exchanged { bucket: bucket.to_owned(), method, object: object.to_owned(), source };
    for &(name, value) in headers {
        action.headers_mut().insert(name, value);
    }
    let request = Request::builder().method(method).uri(action.sign(SKEW).as_str()).header(CONTENT_LENGTH, body.len());
    let request = headers.iter().fold(request, |request, &(name, value)| request.header(name, value));
    let request = request.body(Full::new(body)).map_err(|source| failed(Exchange::Request(source)))?;
    requested(&store.client, SILENCE, request).await.map_err(failed)
}

fn answered(store: &Store, method: Method, object: &str, answer: &Response<Bytes>) -> StoreError {
    let body = String::from_utf8_lossy(answer.body()).into_owned();
    StoreError::Answered { bucket: store.bucket.name().to_owned(), method: method.to_str(), object: object.to_owned(), status: answer.status(), body }
}

fn tagged(store: &Store, object: &str, answer: &Response<Bytes>) -> Result<String, StoreError> {
    match answer.headers().get(ETAG).map(HeaderValue::to_str) {
        Some(Ok(tag)) => Ok(tag.to_owned()),
        Some(Err(ToStrError { .. })) | None => Err(StoreError::Untagged { bucket: store.bucket.name().to_owned(), object: object.to_owned() }),
    }
}

fn holding(store: &Store, object: &str, answer: &Response<Bytes>) -> Result<Holder, StoreError> {
    let at = Stored::Object { bucket: store.bucket.name().to_owned(), object: object.to_owned() };
    read(answer.body()).map_err(|source| StoreError::Unread { at, source })
}

async fn claimed(store: &Store, object: &str, body: Bytes) -> Result<Option<String>, StoreError> {
    let answer = sent(store, object, store.bucket.put_object(Some(&store.key), object), &[(IF_NONE_MATCH.as_str(), "*")], body).await?;
    match answer.status() {
        StatusCode::OK => tagged(store, object, &answer).map(Some),
        StatusCode::PRECONDITION_FAILED => Ok(None),
        StatusCode::NOT_IMPLEMENTED => Err(StoreError::Unconditional { bucket: store.bucket.name().to_owned() }),
        _ => Err(answered(store, Method::Put, object, &answer)),
    }
}

async fn removed(store: &Store, object: &str, tag: Option<&str>) -> Result<bool, StoreError> {
    let condition = tag.map(|tag| (IF_MATCH.as_str(), tag));
    let answer = sent(store, object, store.bucket.delete_object(Some(&store.key), object), condition.as_slice(), Bytes::new()).await?;
    match answer.status() {
        StatusCode::OK | StatusCode::NO_CONTENT => Ok(true),
        StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND => Ok(false),
        _ => Err(answered(store, Method::Delete, object, &answer)),
    }
}

async fn got(store: &Store, object: &str) -> Result<Option<Response<Bytes>>, StoreError> {
    let answer = sent(store, object, store.bucket.get_object(Some(&store.key), object), &[], Bytes::new()).await?;
    match answer.status() {
        StatusCode::OK => Ok(Some(answer)),
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(answered(store, Method::Get, object, &answer)),
    }
}

pub async fn checked(store: &Store) -> Result<(), StoreError> {
    let probe = format!("{}/check", store.backend);
    claimed(store, &probe, Bytes::new()).await?;
    removed(store, &probe, None).await?;
    Ok(())
}

pub async fn locked(store: &Store, unit: Unit, holder: &Holder) -> Result<Lock, StoreError> {
    let lock = object(&store.backend, &unit, Kept::Lock);
    let body = Bytes::from(serde_json::to_vec(holder).map_err(io::Error::from)?);
    loop {
        if let Some(tag) = claimed(store, &lock, body.clone()).await? {
            return Ok(Lock { unit, tag });
        }
        if let Some(held) = got(store, &lock).await? {
            return Err(StoreError::Held { backend: store.backend.clone(), unit, holder: Box::new(holding(store, &lock, &held)?) });
        }
    }
}

pub async fn released(store: &Store, lock: Lock) -> Result<(), StoreError> {
    let Lock { unit, tag } = lock;
    let gone = removed(store, &object(&store.backend, &unit, Kept::Lock), Some(tag.as_str())).await?;
    gone.ok_or_else(|| StoreError::Changed { backend: store.backend.clone(), unit })
}

pub async fn unlocked(store: &Store, unit: Unit) -> Result<Option<Result<Holder, StoreError>>, StoreError> {
    let lock = object(&store.backend, &unit, Kept::Lock);
    let Some(held) = got(store, &lock).await? else { return Ok(None) };
    let gone = removed(store, &lock, Some(tagged(store, &lock, &held)?.as_str())).await?;
    gone.ok_or_else(|| StoreError::Changed { backend: store.backend.clone(), unit })?;
    Ok(Some(holding(store, &lock, &held)))
}

pub async fn sealed(store: &Store, object: &str, root: &Identity, bytes: &[u8]) -> Result<(), StoreError> {
    let encrypted = age::encrypt(&root.to_public(), bytes)?;
    let answer = sent(store, object, store.bucket.put_object(Some(&store.key), object), &[], encrypted.into()).await?;
    match answer.status() {
        StatusCode::OK => Ok(()),
        _ => Err(answered(store, Method::Put, object, &answer)),
    }
}

pub async fn opened(store: &Store, object: &str, root: &Identity) -> Result<Option<Vec<u8>>, StoreError> {
    let held = got(store, object).await?;
    held.map(|held| age::decrypt(root, held.body()).map_err(|source| StoreError::Sealed { object: object.to_owned(), source })).transpose()
}

pub async fn listed(store: &Store, prefix: &str) -> Result<Vec<String>, StoreError> {
    let (mut list, mut keys) = (store.bucket.list_objects_v2(Some(&store.key)), Vec::new());
    list.with_prefix(prefix);
    loop {
        let answer = sent(store, prefix, list.clone(), &[], Bytes::new()).await?;
        let text = match answer.status() {
            StatusCode::OK => str::from_utf8(answer.body()).map_err(|source| StoreError::Unicode { bucket: store.bucket.name().to_owned(), source })?,
            _ => return Err(answered(store, Method::Get, prefix, &answer)),
        };
        let page = ListObjectsV2::parse_response(text).map_err(|source| StoreError::Listing { bucket: store.bucket.name().to_owned(), source })?;
        keys.extend(page.contents.into_iter().map(|content| content.key));
        let Some(token) = page.next_continuation_token else { return Ok(keys) };
        list.with_continuation_token(token);
    }
}
