use core::iter;
use core::time::Duration;
use std::io;

use age::x25519::Identity;
use hmac_sha256::Hash;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_LENGTH, HeaderValue, IF_NONE_MATCH};
use hyper::{Request, StatusCode};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiff::Timestamp;
use rusty_s3::{Bucket, Credentials, Method, S3Action as _, UrlStyle, signing};
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_types::{Name, read};

use crate::StoreError;

const EXPIRES: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct Store {
    bucket: Bucket,
    key: Credentials,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Unit {
    #[display("account")]
    Account,
    #[display("machine/{_0}")]
    Machine(Name),
    #[display("environment/{_0}")]
    Environment(Name),
    #[display("app/{_0}")]
    App(Name),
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
    pub engine: String,
    pub command: String,
    pub started: Timestamp,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    #[serde(default)]
    contents: Vec<Content>,
    next_continuation_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Content {
    key: String,
}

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

#[must_use]
pub fn object(backend: &Name, unit: &Unit, kept: Kept) -> String {
    match kept {
        Kept::State => format!("{backend}/{unit}/state.age"),
        Kept::Credentials => format!("{backend}/{unit}/credentials.age"),
        Kept::Lock => format!("{backend}/{unit}/lock"),
        Kept::History(at) => format!("{backend}/history/{unit}/{}.age", at.strftime("%Y%m%dT%H%M%SZ")),
    }
}

fn client() -> io::Result<Client<HttpsConnector<HttpConnector>, Full<Bytes>>> {
    Ok(Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build()))
}

pub fn reached(bucket: Bucket, key: Credentials) -> io::Result<Store> { Ok(Store { bucket, key, client: client()? }) }

pub async fn r2(bucket: &str, token: &SecretString) -> Result<Store, StoreError> {
    async fn called<T>(client: &Client<HttpsConnector<HttpConnector>, Full<Bytes>>, bearer: &HeaderValue, path: &str) -> Result<(StatusCode, Answer<T>), StoreError>
    where T: DeserializeOwned {
        const API: &str = "https://api.cloudflare.com/client/v4";
        let answer = client.request(Request::get(format!("{API}{path}")).header(AUTHORIZATION, bearer).body(Full::default())?).await?;
        let status = answer.status();
        let body = answer.into_body().collect().await?.to_bytes();
        Ok((status, read(&body).map_err(|source| StoreError::Unreadable { at: path.to_owned(), source })?))
    }
    fn result<T>(path: &str, (status, Answer { result, errors }): (StatusCode, Answer<T>)) -> Result<T, StoreError> {
        match (status, result) {
            (StatusCode::OK, Some(result)) => Ok(result),
            (status, _) => Err(StoreError::Cloudflare { call: path.to_owned(), status, reasons: errors.into_iter().map(|problem| problem.message).collect() }),
        }
    }
    const ACCOUNTS: &str = "/accounts";
    const USER: &str = "/user/tokens/verify";
    let client = client()?;
    let mut bearer = HeaderValue::try_from(format!("Bearer {}", token.expose_secret())).map_err(hyper::http::Error::from)?;
    bearer.set_sensitive(true);
    let accounts: Vec<Identified> = result(ACCOUNTS, called(&client, &bearer, ACCOUNTS).await?)?;
    let [account] = <[_; 1]>::try_from(accounts).map_err(|accounts| StoreError::Accounts { count: accounts.len() })?;
    let scoped = format!("/accounts/{}/tokens/verify", account.id);
    let verified: Identified = match called(&client, &bearer, USER).await? {
        (StatusCode::UNAUTHORIZED, _) => result(&scoped, called(&client, &bearer, &scoped).await?)?,
        user => result(USER, user)?,
    };
    let endpoint = format!("https://{}.r2.cloudflarestorage.com", account.id);
    let bucket = Bucket::new(endpoint.parse().map_err(io::Error::other)?, UrlStyle::Path, bucket.to_owned(), "auto").map_err(|source| StoreError::Bucket { bucket: bucket.to_owned(), source })?;
    let secret = hex::encode(Hash::hash(token.expose_secret().as_bytes()));
    Ok(Store { bucket, key: Credentials::new(verified.id, secret), client })
}

async fn sent(store: &Store, method: Method, url: &str, headers: &[(&str, &str)], body: Bytes) -> Result<(StatusCode, Bytes), StoreError> {
    let request = Request::builder().method(method.to_str()).uri(url).header(CONTENT_LENGTH, body.len());
    let request = headers.iter().fold(request, |request, &(name, value)| request.header(name, value));
    let answer = store.client.request(request.body(Full::new(body))?).await?;
    let status = answer.status();
    Ok((status, answer.into_body().collect().await?.to_bytes()))
}

fn answered(store: &Store, method: Method, object: &str, (status, body): (StatusCode, Bytes)) -> StoreError {
    StoreError::Answered { bucket: store.bucket.name().to_owned(), method: method.to_str(), object: object.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() }
}

async fn claimed(store: &Store, object: &str, body: Bytes) -> Result<bool, StoreError> {
    let absent = (IF_NONE_MATCH.as_str(), "*");
    let mut put = store.bucket.put_object(Some(&store.key), object);
    put.headers_mut().insert(absent.0, absent.1);
    let answer = sent(store, Method::Put, put.sign(EXPIRES).as_str(), &[absent], body).await?;
    match answer.0 {
        StatusCode::OK => Ok(true),
        StatusCode::PRECONDITION_FAILED => Ok(false),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err(answered(store, Method::Put, object, answer)),
        status => Err(StoreError::Unlocking { bucket: store.bucket.name().to_owned(), status }),
    }
}

async fn removed(store: &Store, object: &str) -> Result<(), StoreError> {
    let answer = sent(store, Method::Delete, store.bucket.delete_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], Bytes::new()).await?;
    match answer.0 {
        StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
        _ => Err(answered(store, Method::Delete, object, answer)),
    }
}

async fn got(store: &Store, object: &str) -> Result<Option<Bytes>, StoreError> {
    let answer = sent(store, Method::Get, store.bucket.get_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], Bytes::new()).await?;
    match answer {
        (StatusCode::OK, body) => Ok(Some(body)),
        (StatusCode::NOT_FOUND, _) => Ok(None),
        answer => Err(answered(store, Method::Get, object, answer)),
    }
}

pub async fn checked(store: &Store, backend: &Name) -> Result<(), StoreError> {
    let probe = format!("{backend}/check");
    claimed(store, &probe, Bytes::new()).await?;
    removed(store, &probe).await
}

pub async fn locked(store: &Store, backend: &Name, unit: &Unit, holder: &Holder) -> Result<(), StoreError> {
    let lock = object(backend, unit, Kept::Lock);
    let body = Bytes::from(serde_json::to_vec(holder).map_err(io::Error::from)?);
    loop {
        if claimed(store, &lock, body.clone()).await? {
            return Ok(());
        }
        if let Some(held) = got(store, &lock).await? {
            let named = read(&held).map_err(|source| StoreError::Unreadable { at: lock.clone(), source })?;
            return Err(StoreError::Held { backend: backend.clone(), unit: unit.clone(), holder: Box::new(named) });
        }
    }
}

pub async fn released(store: &Store, backend: &Name, unit: &Unit) -> Result<(), StoreError> { removed(store, &object(backend, unit, Kept::Lock)).await }

pub async fn sealed(store: &Store, object: &str, root: &Identity, bytes: &[u8]) -> Result<(), StoreError> {
    let encrypted = age::encrypt(&root.to_public(), bytes)?;
    let answer = sent(store, Method::Put, store.bucket.put_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], encrypted.into()).await?;
    match answer.0 {
        StatusCode::OK => Ok(()),
        _ => Err(answered(store, Method::Put, object, answer)),
    }
}

pub async fn opened(store: &Store, object: &str, root: &Identity) -> Result<Option<Vec<u8>>, StoreError> {
    let held = got(store, object).await?;
    held.map(|held| age::decrypt(root, &held).map_err(|source| StoreError::Sealed { object: object.to_owned(), source })).transpose()
}

pub async fn listed(store: &Store, prefix: &str) -> Result<Vec<String>, StoreError> {
    let (mut keys, mut next) = (Vec::new(), None::<String>);
    loop {
        let query = next.iter().map(|token| ("continuation-token", token.as_str())).chain([("list-type", "2"), ("prefix", prefix)]);
        let (key, secret, token, region) = (store.key.key(), store.key.secret(), store.key.token(), store.bucket.region());
        let url = signing::sign(&Timestamp::now(), Method::Get, store.bucket.base_url().clone(), key, secret, token, region, EXPIRES.as_secs(), query, iter::empty());
        let answer = sent(store, Method::Get, url.as_str(), &[], Bytes::new()).await?;
        let body = match answer {
            (StatusCode::OK, body) => body,
            answer => return Err(answered(store, Method::Get, prefix, answer)),
        };
        let page = quick_xml::de::from_reader::<_, Page>(&*body).map_err(|source| StoreError::Listing { bucket: store.bucket.name().to_owned(), source })?;
        keys.extend(page.contents.into_iter().map(|content| content.key));
        let Some(continued) = page.next_continuation_token else { return Ok(keys) };
        next = Some(continued);
    }
}
