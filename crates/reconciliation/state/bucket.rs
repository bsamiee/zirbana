use std::io;

use age::x25519::Identity;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use bytes::Bytes;
use http::{Method, StatusCode};
use jiff::Timestamp;
use secrecy::{ExposeSecret as _, SecretString};
use semver::Version;
use serde::{Deserialize, Serialize};
use zirbana_document::{Name, read};
use zirbana_plan::StateUnit;

use crate::{StateError, StateLocation};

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

struct Held {
    tag: Option<String>,
    body: Bytes,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    backend: Name,
    bucket: String,
    client: Client,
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

#[must_use]
pub fn reached(backend: Name, bucket: String, endpoint: String, region: String, id: String, secret: &SecretString) -> Store {
    let shared = SdkConfig::builder()
        .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
        .region(Region::new(region))
        .endpoint_url(endpoint)
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(id, secret.expose_secret(), None, None, env!("CARGO_PKG_NAME"))))
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .retry_config(RetryConfig::disabled())
        .build();
    Store { backend, bucket, client: Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).build()) }
}

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }

fn failed<E>(store: &Store, method: Method, object: &str, failure: SdkError<E, HttpResponse>) -> StateError
where aws_sdk_s3::Error: From<E> {
    let (bucket, object) = (store.bucket.clone(), object.to_owned());
    match failure {
        SdkError::ServiceError(context) => {
            let body = String::from_utf8_lossy(context.raw().body().bytes().unwrap_or_default()).into_owned();
            StateError::Answered { bucket, method, object, status: context.raw().status().into(), body }
        }
        unanswered => StateError::Exchanged { bucket, method, object, source: Box::new(unanswered.map_service_error(aws_sdk_s3::Error::from)) },
    }
}

fn tagged(store: &Store, object: &str, tag: Option<String>) -> Result<String, StateError> { tag.ok_or_else(|| StateError::Untagged { bucket: store.bucket.clone(), object: object.to_owned() }) }

fn holding(store: &Store, object: &str, held: &Held) -> Result<Holder, StateError> {
    let at = StateLocation::Object { bucket: store.bucket.clone(), object: object.to_owned() };
    read(&held.body).map_err(|source| StateError::Unread { at, source })
}

async fn claimed(store: &Store, object: &str, body: Bytes) -> Result<Option<String>, StateError> {
    match store.client.put_object().bucket(&store.bucket).key(object).if_none_match("*").body(ByteStream::from(body)).send().await {
        Ok(written) => tagged(store, object, written.e_tag).map(Some),
        Err(failure) => match status(&failure) {
            Some(StatusCode::PRECONDITION_FAILED) => Ok(None),
            Some(StatusCode::NOT_IMPLEMENTED) => Err(StateError::Unconditional { bucket: store.bucket.clone() }),
            _ => Err(failed(store, Method::PUT, object, failure)),
        },
    }
}

async fn removed(store: &Store, object: &str, tag: Option<&str>) -> Result<bool, StateError> {
    match store.client.delete_object().bucket(&store.bucket).key(object).set_if_match(tag.map(str::to_owned)).send().await {
        Ok(_) => Ok(true),
        Err(failure) => match status(&failure) {
            Some(StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND) => Ok(false),
            _ => Err(failed(store, Method::DELETE, object, failure)),
        },
    }
}

async fn got(store: &Store, object: &str) -> Result<Option<Held>, StateError> {
    let answer = match store.client.get_object().bucket(&store.bucket).key(object).send().await {
        Ok(answer) => answer,
        Err(failure) if failure.as_service_error().is_some_and(GetObjectError::is_no_such_key) => return Ok(None),
        Err(failure) => return Err(failed(store, Method::GET, object, failure)),
    };
    let body = answer.body.collect().await.map_err(|source| StateError::Broken { bucket: store.bucket.clone(), object: object.to_owned(), source })?;
    Ok(Some(Held { tag: answer.e_tag, body: body.into_bytes() }))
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
    let gone = removed(store, &lock, Some(tagged(store, &lock, held.tag.clone())?.as_str())).await?;
    gone.ok_or_else(|| StateError::Changed { backend: store.backend.clone(), unit })?;
    Ok(Some(holding(store, &lock, &held)))
}

pub async fn sealed(store: &Store, object: &str, root: &Identity, bytes: &[u8]) -> Result<(), StateError> {
    let encrypted = age::encrypt(&root.to_public(), bytes)?;
    let written = store.client.put_object().bucket(&store.bucket).key(object).body(ByteStream::from(encrypted)).send().await;
    written.map(drop).map_err(|failure| failed(store, Method::PUT, object, failure))
}

pub async fn opened(store: &Store, object: &str, root: &Identity) -> Result<Option<Vec<u8>>, StateError> {
    let held = got(store, object).await?;
    held.map(|held| age::decrypt(root, &held.body).map_err(|source| StateError::Sealed { object: object.to_owned(), source })).transpose()
}

pub async fn listed(store: &Store, prefix: &str) -> Result<Vec<String>, StateError> {
    let pages = store.client.list_objects_v2().bucket(&store.bucket).prefix(prefix).into_paginator().send().try_collect().await;
    let pages = pages.map_err(|failure| failed(store, Method::GET, prefix, failure))?;
    Ok(pages.into_iter().flat_map(|page| page.contents.into_iter().flatten()).filter_map(|content| content.key).collect())
}
