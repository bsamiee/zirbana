//! The bucket form: the account's bucket holds each unit's OpenTofu state, its generated credentials, and its history, each encrypted to the
//! root key, and one lock object per unit, taken by a write under `If-None-Match: *` (`ARCHITECTURE.md` section 02.3, decision 548).
//!
//! Each call is presigned by `rusty-s3` and sent by `hyper` over `hyper-rustls`, the conditional header among the signed ones, and a listing
//! is signed by `signing::sign` and read by `quick-xml`, so no second client, TLS stack, or XML reader enters (gaps 04.1 01 and 02 of
//! `research/phase-07-plan.md`).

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

/// How long a presigned call stays valid, long past its send.
const EXPIRES: Duration = Duration::from_secs(60);

/// The account's bucket, its key, and the one client every call of a command sends through.
#[derive(Debug)]
pub struct Store {
    bucket: Bucket,
    key: Credentials,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

/// A unit of a named environment, which holds one lock and one state, by the spelling its objects sit under (gap 04.5 01).
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Unit {
    /// The account's zones, `backup` bucket, and secret-store configs.
    #[display("account")]
    Account,
    /// One machine, its vendor resource and its baseline.
    #[display("machine/{_0}")]
    Machine(Name),
    /// An environment's parts, proxy, routes, and records.
    #[display("environment/{_0}")]
    Environment(Name),
    /// An app's image and release.
    #[display("app/{_0}")]
    App(Name),
}

/// What a unit keeps in the bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Its OpenTofu state.
    State,
    /// Its parts' generated credentials, read by later units by a plain `GET` (gap 04.1 10).
    Credentials,
    /// Its lock, which names the run holding it.
    Lock,
    /// The record of the run that applied it at this instant.
    History(Timestamp),
}

/// The run that holds a unit's lock, as its lock's JSON names it: no expiry, its holder's `DELETE` releasing it (gap 04.1 04).
///
/// A field a later engine adds is read past, so an older engine still names the holder it refuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub engine: String,
    pub command: String,
    pub started: Timestamp,
}

/// A listing's page, as `ListObjectsV2` answers it.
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

/// What Cloudflare's API answers, its `result` where it succeeds and its `errors` where it does not.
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

/// An account, or a token, of Cloudflare, by its id.
#[derive(Deserialize)]
struct Identified {
    id: String,
}

/// The object `kept` of `unit` sits at (gaps 04.1 03 and 10).
///
/// A unit's state, credentials, and lock sit at `<backend>/<unit>/state.age`, `credentials.age`, and `lock`, and a run's history at
/// `<backend>/history/<unit>/<time>.age`, the time in UTC to the second in ISO 8601's basic form, so a listing by prefix comes in the order of
/// the runs.
#[must_use]
pub fn object(backend: &Name, unit: &Unit, kept: Kept) -> String {
    match kept {
        Kept::State => format!("{backend}/{unit}/state.age"),
        Kept::Credentials => format!("{backend}/{unit}/credentials.age"),
        Kept::Lock => format!("{backend}/{unit}/lock"),
        Kept::History(at) => format!("{backend}/history/{unit}/{}.age", at.strftime("%Y%m%dT%H%M%SZ")),
    }
}

/// The client every call sends through, which trusts this computer's own roots, as each fetch does.
fn client() -> io::Result<Client<HttpsConnector<HttpConnector>, Full<Bytes>>> {
    Ok(Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build()))
}

/// The store of `bucket`, reached with `key`.
pub fn reached(bucket: Bucket, key: Credentials) -> io::Result<Store> { Ok(Store { bucket, key, client: client()? }) }

/// The store of the R2 bucket `bucket`, reached with Cloudflare's API token `token` alone.
///
/// Its S3 key is the token's id with the SHA-256 of the token as its secret, and its endpoint that of the one account the token reaches
/// (decision 187), as Cloudflare derives an R2 key from an API token: a user token's id is read at `/user/tokens/verify`, and an account
/// token's at its account's.
pub async fn r2(bucket: &str, token: &SecretString) -> Result<Store, StoreError> {
    /// One `GET` of Cloudflare's API at `path`, and its answer.
    async fn called<T>(client: &Client<HttpsConnector<HttpConnector>, Full<Bytes>>, bearer: &HeaderValue, path: &str) -> Result<(StatusCode, Answer<T>), StoreError>
    where T: DeserializeOwned {
        const API: &str = "https://api.cloudflare.com/client/v4";
        let answer = client.request(Request::get(format!("{API}{path}")).header(AUTHORIZATION, bearer).body(Full::default())?).await?;
        let status = answer.status();
        let body = answer.into_body().collect().await?.to_bytes();
        Ok((status, read(&body).map_err(|source| StoreError::Unreadable { at: path.to_owned(), source })?))
    }
    /// The `result` of an answer to `path`, refused with Cloudflare's reasons where it answers anything but 200.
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

/// Sends one request presigned at `url`, carrying `headers`, which its signature names, and `body`, and reads the whole answer.
///
/// Its length goes with it whatever its size, since `hyper` sends none for an empty body and R2 answers such a `PUT` 411.
async fn sent(store: &Store, method: Method, url: &str, headers: &[(&str, &str)], body: Bytes) -> Result<(StatusCode, Bytes), StoreError> {
    let request = Request::builder().method(method.to_str()).uri(url).header(CONTENT_LENGTH, body.len());
    let request = headers.iter().fold(request, |request, &(name, value)| request.header(name, value));
    let answer = store.client.request(request.body(Full::new(body))?).await?;
    let status = answer.status();
    Ok((status, answer.into_body().collect().await?.to_bytes()))
}

/// The refusal of an answer whose status its call does not take, naming the object it was sent for and what the bucket said.
fn answered(store: &Store, method: Method, object: &str, (status, body): (StatusCode, Bytes)) -> StoreError {
    StoreError::Answered { bucket: store.bucket.name().to_owned(), method: method.to_str(), object: object.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() }
}

/// Writes `body` at `object` where no object sits there: true where this write made it, false where one sat there (decision 548).
///
/// A refused key or bucket names its answer, and any other answer refuses the bucket as one that holds no lock, as B2 answers 501.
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

/// Removes `object`, an absent one included.
async fn removed(store: &Store, object: &str) -> Result<(), StoreError> {
    let answer = sent(store, Method::Delete, store.bucket.delete_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], Bytes::new()).await?;
    match answer.0 {
        StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
        _ => Err(answered(store, Method::Delete, object, answer)),
    }
}

/// The bytes of `object`, none where the bucket holds none.
async fn got(store: &Store, object: &str) -> Result<Option<Bytes>, StoreError> {
    let answer = sent(store, Method::Get, store.bucket.get_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], Bytes::new()).await?;
    match answer {
        (StatusCode::OK, body) => Ok(Some(body)),
        (StatusCode::NOT_FOUND, _) => Ok(None),
        answer => Err(answered(store, Method::Get, object, answer)),
    }
}

/// Checks that the store's bucket holds a lock, refusing it by name where it does not (decision 548, gap 04.1 09).
///
/// It writes `<backend>/check` under `If-None-Match: *` and removes it, and a bucket that answers that write with neither 200 nor 412 holds no
/// lock.
pub async fn checked(store: &Store, backend: &Name) -> Result<(), StoreError> {
    let probe = format!("{backend}/check");
    claimed(store, &probe, Bytes::new()).await?;
    removed(store, &probe).await
}

/// Takes the lock of `unit` for `holder`, refused naming the run that holds it.
///
/// A lock its holder releases between this write and the read of its holder is taken again.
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

/// Releases the lock of `unit` by a plain `DELETE`, which its holder alone sends, so no compare is needed (gap 04.1 05).
pub async fn released(store: &Store, backend: &Name, unit: &Unit) -> Result<(), StoreError> { removed(store, &object(backend, unit, Kept::Lock)).await }

/// Writes `bytes` at `object`, encrypted to the root key's recipient.
pub async fn sealed(store: &Store, object: &str, root: &Identity, bytes: &[u8]) -> Result<(), StoreError> {
    let encrypted = age::encrypt(&root.to_public(), bytes)?;
    let answer = sent(store, Method::Put, store.bucket.put_object(Some(&store.key), object).sign(EXPIRES).as_str(), &[], encrypted.into()).await?;
    match answer.0 {
        StatusCode::OK => Ok(()),
        _ => Err(answered(store, Method::Put, object, answer)),
    }
}

/// The bytes at `object`, decrypted by the root key, none where the bucket holds none.
pub async fn opened(store: &Store, object: &str, root: &Identity) -> Result<Option<Vec<u8>>, StoreError> {
    let held = got(store, object).await?;
    held.map(|held| age::decrypt(root, &held).map_err(|source| StoreError::Sealed { object: object.to_owned(), source })).transpose()
}

/// Each object whose key begins with `prefix`, in key order, read page by page.
pub async fn listed(store: &Store, prefix: &str) -> Result<Vec<String>, StoreError> {
    let (mut keys, mut next) = (Vec::new(), None::<String>);
    loop {
        // Signed query parameters, sorted by name as `signing::sign` takes them.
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
