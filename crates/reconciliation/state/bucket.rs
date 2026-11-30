use core::time::Duration;
use std::io;

use age::x25519::Identity;
use bytes::Bytes;
use jiff::Timestamp;
use reqwest::header::{CONTENT_LENGTH, ETAG, HeaderMap, IF_MATCH, IF_NONE_MATCH, ToStrError};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, Credentials, Method, S3Action};
use semver::Version;
use serde::{Deserialize, Serialize};
use zirbana_document::{Name, read};
use zirbana_plan::StateUnit;

use crate::{StateError, StateLocation};

// --- [CONSTANTS] -----------------------------------------------------------------------

const SILENCE: Duration = Duration::from_secs(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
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
    unit: StateUnit,
    tag: String,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    backend: Name,
    bucket: Bucket,
    key: Credentials,
    client: Client,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &StateUnit, kept: ObjectKind) -> String {
    match kept {
        ObjectKind::State => format!("{backend}/{unit}/state.age"),
        ObjectKind::Credentials => format!("{backend}/{unit}/credentials.age"),
        ObjectKind::Lock => format!("{backend}/{unit}/lock"),
        ObjectKind::History(at) => format!("{backend}/history/{unit}/{}.age", at.strftime("%Y%m%dT%H%M%SZ")),
    }
}

#[must_use]
pub fn bucket(backend: &Name) -> String { format!("{backend}-state") }

pub fn reached(backend: Name, bucket: Bucket, key: Credentials) -> Result<Store, StateError> {
    let client = Client::builder().https_only(true).redirect(Policy::none()).connect_timeout(SILENCE).read_timeout(SILENCE).build().map_err(StateError::Client)?;
    Ok(Store { backend, bucket, key, client })
}

async fn sent<'action, A>(store: &Store, object: &str, mut action: A, headers: &[(&'action str, &'action str)], body: Bytes) -> Result<Answer, StateError>
where A: S3Action<'action> {
    const SKEW: Duration = Duration::from_mins(15);
    let (bucket, method) = (store.bucket.name(), A::METHOD.to_str());
    let failed = |source| StateError::Exchanged { bucket: bucket.to_owned(), method, object: object.to_owned(), source };
    for &(name, value) in headers {
        action.headers_mut().insert(name, value);
    }
    #[expect(clippy::expect_used, reason = "Each rusty-s3 action names its HTTP method by one of the standard tokens, which every HTTP method parse accepts")]
    let verb = reqwest::Method::from_bytes(method.as_bytes()).expect("a standard HTTP method");
    let request = store.client.request(verb, action.sign(SKEW)).header(CONTENT_LENGTH, body.len());
    let request = headers.iter().fold(request, |request, &(name, value)| request.header(name, value));
    let answer = request.body(body).send().await.map_err(failed)?;
    let (status, received) = (answer.status(), answer.headers().clone());
    Ok(Answer { status, headers: received, body: answer.bytes().await.map_err(failed)? })
}

fn answered(store: &Store, method: Method, object: &str, answer: &Answer) -> StateError {
    let body = String::from_utf8_lossy(&answer.body).into_owned();
    StateError::Answered { bucket: store.bucket.name().to_owned(), method: method.to_str(), object: object.to_owned(), status: answer.status, body }
}

fn tagged(store: &Store, object: &str, answer: &Answer) -> Result<String, StateError> {
    match answer.headers.get(ETAG).map(|tag| tag.to_str()) {
        Some(Ok(tag)) => Ok(tag.to_owned()),
        Some(Err(ToStrError { .. })) | None => Err(StateError::Untagged { bucket: store.bucket.name().to_owned(), object: object.to_owned() }),
    }
}

fn holding(store: &Store, object: &str, answer: &Answer) -> Result<Holder, StateError> {
    let at = StateLocation::Object { bucket: store.bucket.name().to_owned(), object: object.to_owned() };
    read(&answer.body).map_err(|source| StateError::Unread { at, source })
}

async fn claimed(store: &Store, object: &str, body: Bytes) -> Result<Option<String>, StateError> {
    let answer = sent(store, object, store.bucket.put_object(Some(&store.key), object), &[(IF_NONE_MATCH.as_str(), "*")], body).await?;
    match answer.status {
        StatusCode::OK => tagged(store, object, &answer).map(Some),
        StatusCode::PRECONDITION_FAILED => Ok(None),
        StatusCode::NOT_IMPLEMENTED => Err(StateError::Unconditional { bucket: store.bucket.name().to_owned() }),
        _ => Err(answered(store, Method::Put, object, &answer)),
    }
}

async fn removed(store: &Store, object: &str, tag: Option<&str>) -> Result<bool, StateError> {
    let condition = tag.map(|tag| (IF_MATCH.as_str(), tag));
    let answer = sent(store, object, store.bucket.delete_object(Some(&store.key), object), condition.as_slice(), Bytes::new()).await?;
    match answer.status {
        StatusCode::OK | StatusCode::NO_CONTENT => Ok(true),
        StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND => Ok(false),
        _ => Err(answered(store, Method::Delete, object, &answer)),
    }
}

async fn got(store: &Store, object: &str) -> Result<Option<Answer>, StateError> {
    let answer = sent(store, object, store.bucket.get_object(Some(&store.key), object), &[], Bytes::new()).await?;
    match answer.status {
        StatusCode::OK => Ok(Some(answer)),
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(answered(store, Method::Get, object, &answer)),
    }
}

pub async fn checked(store: &Store) -> Result<(), StateError> {
    let probe = format!("{}/check", store.backend);
    claimed(store, &probe, Bytes::new()).await?;
    removed(store, &probe, None).await?;
    Ok(())
}

pub async fn locked(store: &Store, unit: StateUnit, holder: &Holder) -> Result<Lock, StateError> {
    let lock = object(&store.backend, &unit, ObjectKind::Lock);
    let body = Bytes::from(serde_json::to_vec(holder).map_err(io::Error::from)?);
    loop {
        if let Some(tag) = claimed(store, &lock, body.clone()).await? {
            return Ok(Lock { unit, tag });
        }
        if let Some(held) = got(store, &lock).await? {
            return Err(StateError::Held { backend: store.backend.clone(), unit, holder: Box::new(holding(store, &lock, &held)?) });
        }
    }
}

pub async fn released(store: &Store, lock: Lock) -> Result<(), StateError> {
    let Lock { unit, tag } = lock;
    let gone = removed(store, &object(&store.backend, &unit, ObjectKind::Lock), Some(tag.as_str())).await?;
    gone.ok_or_else(|| StateError::Changed { backend: store.backend.clone(), unit })
}

pub async fn unlocked(store: &Store, unit: StateUnit) -> Result<Option<Result<Holder, StateError>>, StateError> {
    let lock = object(&store.backend, &unit, ObjectKind::Lock);
    let Some(held) = got(store, &lock).await? else { return Ok(None) };
    let gone = removed(store, &lock, Some(tagged(store, &lock, &held)?.as_str())).await?;
    gone.ok_or_else(|| StateError::Changed { backend: store.backend.clone(), unit })?;
    Ok(Some(holding(store, &lock, &held)))
}

pub async fn sealed(store: &Store, object: &str, root: &Identity, bytes: &[u8]) -> Result<(), StateError> {
    let encrypted = age::encrypt(&root.to_public(), bytes)?;
    let answer = sent(store, object, store.bucket.put_object(Some(&store.key), object), &[], encrypted.into()).await?;
    match answer.status {
        StatusCode::OK => Ok(()),
        _ => Err(answered(store, Method::Put, object, &answer)),
    }
}

pub async fn opened(store: &Store, object: &str, root: &Identity) -> Result<Option<Vec<u8>>, StateError> {
    let held = got(store, object).await?;
    held.map(|held| age::decrypt(root, &held.body).map_err(|source| StateError::Sealed { object: object.to_owned(), source })).transpose()
}

pub async fn listed(store: &Store, prefix: &str) -> Result<Vec<String>, StateError> {
    let (mut list, mut keys) = (store.bucket.list_objects_v2(Some(&store.key)), Vec::new());
    list.with_prefix(prefix);
    loop {
        let answer = sent(store, prefix, list.clone(), &[], Bytes::new()).await?;
        let text = match answer.status {
            StatusCode::OK => str::from_utf8(&answer.body).map_err(|source| StateError::Unicode { bucket: store.bucket.name().to_owned(), source })?,
            _ => return Err(answered(store, Method::Get, prefix, &answer)),
        };
        let page = ListObjectsV2::parse_response(text).map_err(|source| StateError::Listing { bucket: store.bucket.name().to_owned(), source })?;
        keys.extend(page.contents.into_iter().map(|content| content.key));
        let Some(token) = page.next_continuation_token else { return Ok(keys) };
        list.with_continuation_token(token);
    }
}
