use std::collections::{BTreeSet, HashMap};
use std::io;

use age::x25519::Identity;
use aws_config::BehaviorVersion;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::{Method, StatusCode};
use jiff::Timestamp;
use nonempty_collections::nev;
use secrecy::{ExposeSecret, SecretString};
use semver::Version;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::{Name, read};
use zirbana_plan::StateUnit;

use crate::{StateError, StateLocation};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum ObjectKind {
    State,
    Credentials,
    #[display("history {_0}")]
    History(Revision),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    #[must_use]
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }

    #[must_use]
    pub fn object(self, backend: &Name, unit: &StateUnit) -> String { format!("{backend}/{unit}/history/{}.age", self.id) }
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
pub struct BucketCredentials {
    pub id: String,
    pub secret: SecretString,
    pub session: Option<SecretString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    revision: Revision,
    previous: Option<Revision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archived {
    revision: Revision,
    sealed: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    version: Uuid,
    claim: Option<Holder>,
    state: Option<String>,
    credentials: Option<String>,
    history: Option<Revision>,
    archive: Option<Archived>,
}

#[derive(Debug)]
struct Stored {
    tag: String,
    record: Unit,
}

struct ReadObject {
    tag: Option<String>,
    body: Vec<u8>,
    metadata: Option<HashMap<String, String>>,
}

const HISTORY_LINK: &str = "history";

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    backend: Name,
    bucket: String,
    client: Client,
}

#[derive(Debug)]
#[must_use]
pub struct Lock<'store> {
    store: &'store Store,
    unit: StateUnit,
    stored: Stored,
    writing: Option<Unit>,
}

impl Store {
    // --- [CONNECTION]

    pub async fn aws(backend: Name, bucket: String, region: Option<String>) -> Result<Self, StateError> {
        let http = aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https();
        let config = aws_config::defaults(BehaviorVersion::latest()).http_client(http);
        let config = match region {
            Some(region) => config.region(Region::new(region)),
            None => config,
        };
        let shared = config.load().await;
        shared.region().is_some().ok_or_else(|| StateError::Setting { bucket: bucket.clone(), variable: "AWS_REGION" })?;
        Ok(Self::connected(backend, bucket, &shared, false))
    }

    #[must_use]
    pub fn compatible(backend: Name, bucket: String, endpoint: String, region: String, credentials: &BucketCredentials) -> Self {
        let BucketCredentials { id, secret, session } = credentials;
        let identity = Credentials::new(id, secret.expose_secret(), session.as_ref().map(|token| token.expose_secret().to_owned()), None, env!("CARGO_PKG_NAME"));
        let shared = SdkConfig::builder()
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
            .region(Region::new(region))
            .endpoint_url(endpoint)
            .credentials_provider(aws_sdk_s3::config::SharedCredentialsProvider::new(identity))
            .build();
        Self::connected(backend, bucket, &shared, true)
    }

    fn connected(backend: Name, bucket: String, config: &SdkConfig, path_style: bool) -> Self {
        let config = aws_sdk_s3::config::Builder::from(config)
            .behavior_version(BehaviorVersion::latest())
            .force_path_style(path_style)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(RetryConfig::disabled())
            .build();
        Self { backend, bucket, client: Client::from_conf(config) }
    }

    // --- [STATE]

    pub async fn lock(&self, unit: StateUnit, holder: &Holder) -> Result<Lock<'_>, StateError> {
        let load = self.get(&unit).await?;
        let (mut record, tag) = load.map_or_else(|| (Unit::default(), None), |Stored { tag, record }| (record, Some(tag)));
        if let Some(held) = record.claim {
            return Err(self.held(unit, held));
        }
        record.version = Uuid::new_v4();
        record.claim = Some(holder.clone());
        match self.put(&unit, &record, tag.as_deref()).await? {
            Some(tag) => Ok(Lock { store: self, unit, stored: Stored { tag, record }, writing: None }),
            None => match self.get(&unit).await?.and_then(|held| held.record.claim) {
                Some(claim) => Err(self.held(unit, claim)),
                None => Err(self.changed(unit)),
            },
        }
    }

    pub async fn unlock(&self, unit: StateUnit) -> Result<Option<Holder>, StateError> {
        let Some(Stored { tag, mut record }) = self.get(&unit).await? else { return Ok(None) };
        let Some(claim) = record.claim.take() else { return Ok(None) };
        record.version = Uuid::new_v4();
        self.put(&unit, &record, Some(&tag)).await?.ok_or_else(|| self.changed(unit))?;
        Ok(Some(claim))
    }

    pub async fn open(&self, unit: &StateUnit, kind: ObjectKind, root: &Identity) -> Result<Option<Vec<u8>>, StateError> {
        let key = object(&self.backend, unit);
        let Some(Stored { tag: _, record }) = self.get(unit).await? else { return Ok(None) };
        let sealed = match kind {
            ObjectKind::State => record.state,
            ObjectKind::Credentials => record.credentials,
            ObjectKind::History(revision) => {
                if record.archive.as_ref().is_some_and(|archive| archive.revision == revision) {
                    return record.archive.map(|archive| decrypt(root, &key, kind, archive.sealed.as_bytes())).transpose();
                }
                let chain = self.history(unit, record.history, Some(revision)).await?;
                if chain.last() == Some(&revision) {
                    let archived = revision.object(&self.backend, unit);
                    let read = self.read_object(&archived).await?.ok_or_else(|| self.broken_history(archived.clone()))?;
                    return age::decrypt(root, &read.body).map(Some).map_err(|source| StateError::Sealed { object: archived, source });
                }
                None
            }
        };
        sealed.map(|ciphertext| decrypt(root, &key, kind, ciphertext.as_bytes())).transpose()
    }

    pub async fn revisions(&self, unit: &StateUnit) -> Result<Vec<Revision>, StateError> {
        let Some(Stored { tag: _, record }) = self.get(unit).await? else { return Ok(Vec::new()) };
        let committed = self.history(unit, record.history, None).await?;
        Ok(record.archive.into_iter().map(|archive| archive.revision).chain(committed).collect())
    }

    async fn history(&self, unit: &StateUnit, mut next: Option<Revision>, until: Option<Revision>) -> Result<Vec<Revision>, StateError> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(revision) = next {
            let key = revision.object(&self.backend, unit);
            seen.insert(revision.id).ok_or_else(|| self.broken_history(key.clone()))?;
            let link = self.link(&key).await?.filter(|link| link.revision == revision).ok_or_else(|| self.broken_history(key))?;
            found.push(revision);
            if Some(revision) == until {
                break;
            }
            next = link.previous;
        }
        Ok(found)
    }

    // --- [CALLS]

    async fn put(&self, unit: &StateUnit, record: &Unit, tag: Option<&str>) -> Result<Option<String>, StateError> {
        let body = serde_json::to_vec(record).map_err(io::Error::from)?;
        self.write(&object(&self.backend, unit), &body, tag, None).await
    }

    async fn write(&self, key: &str, body: &[u8], tag: Option<&str>, link: Option<&str>) -> Result<Option<String>, StateError> {
        let put = self.client.put_object().bucket(&self.bucket).key(key).body(ByteStream::from(body.to_vec()));
        let put = match link {
            Some(link) => put.metadata(HISTORY_LINK, link),
            None => put,
        };
        let put = match tag {
            Some(tag) => put.if_match(tag),
            None => put.if_none_match("*"),
        };
        let (conflict, uncertain) = match put.send().await {
            Ok(written) => match self.tag(key, written.e_tag) {
                Ok(written_tag) => return Ok(Some(written_tag)),
                Err(untagged) => (false, untagged),
            },
            Err(failure) if status(&failure) == Some(StatusCode::NOT_IMPLEMENTED) => return Err(StateError::Unconditional { bucket: self.bucket.clone() }),
            Err(failure) => {
                let status = status(&failure);
                let conflict = matches!(status, Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED))
                    || tag.is_some() && status == Some(StatusCode::NOT_FOUND) && matches!(failure.as_service_error().and_then(ProvideErrorMetadata::code), Some("NoSuchKey" | "NotFound"));
                let uncertain =
                    conflict || status.is_some_and(|status| status.is_server_error()) || matches!(failure, SdkError::TimeoutError(_) | SdkError::DispatchFailure(_) | SdkError::ResponseError(_));
                let failed = self.failure(Method::PUT, key, failure);
                if !uncertain {
                    return Err(failed);
                }
                (conflict, failed)
            }
        };
        match self.read_object(key).await {
            Ok(Some(confirmed)) if confirmed.body == body && confirmed.metadata.as_ref().and_then(|metadata| metadata.get(HISTORY_LINK)).map(String::as_str) == link =>
                self.tag(key, confirmed.tag).map(Some),
            Ok(_) if conflict => Ok(None),
            _ => Err(uncertain),
        }
    }

    async fn read_object(&self, object: &str) -> Result<Option<ReadObject>, StateError> {
        match self.client.get_object().bucket(&self.bucket).key(object).send().await {
            Ok(answer) => {
                let body = answer.body.collect().await.map_err(|source| StateError::Broken { bucket: self.bucket.clone(), object: object.to_owned(), source })?;
                Ok(Some(ReadObject { tag: answer.e_tag, body: body.into_bytes().to_vec(), metadata: answer.metadata }))
            }
            Err(failure) if failure.as_service_error().is_some_and(GetObjectError::is_no_such_key) => Ok(None),
            Err(failure) => Err(self.failure(Method::GET, object, failure)),
        }
    }

    async fn link(&self, object: &str) -> Result<Option<Link>, StateError> {
        match self.client.head_object().bucket(&self.bucket).key(object).send().await {
            Ok(answer) => {
                let link = answer.metadata().and_then(|metadata| metadata.get(HISTORY_LINK)).ok_or_else(|| self.broken_history(object.to_owned()))?;
                let at = StateLocation::Object { bucket: self.bucket.clone(), object: object.to_owned() };
                read(link.as_bytes()).map(Some).map_err(|source| StateError::Unread { at, source })
            }
            Err(failure) if status(&failure) == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(failure) => Err(self.failure(Method::HEAD, object, failure)),
        }
    }

    async fn get(&self, unit: &StateUnit) -> Result<Option<Stored>, StateError> {
        let key = object(&self.backend, unit);
        match self.read_object(&key).await? {
            Some(answer) => {
                let tag = self.tag(&key, answer.tag)?;
                let at = StateLocation::Object { bucket: self.bucket.clone(), object: key };
                let record = read(&answer.body).map_err(|source| StateError::Unread { at, source })?;
                Ok(Some(Stored { tag, record }))
            }
            None => {
                let prefix = format!("{}/{unit}/", self.backend);
                let history = format!("{}/history/{unit}/", self.backend);
                let occupied = async |namespace: &str| {
                    let mut pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(namespace).max_keys(2).into_paginator().send();
                    while let Some(page) = pages.try_next().await.map_err(|failure| self.failure(Method::GET, namespace, failure))? {
                        if let Some(object) = page.contents.into_iter().flatten().filter_map(|entry| entry.key).find(|other| other != &key) {
                            return Ok::<_, StateError>(Some(object));
                        }
                    }
                    Ok(None)
                };
                match tokio::join!(occupied(&prefix), occupied(&history)) {
                    (Ok(current), Ok(previous)) => current.or(previous).map_or_else(|| Ok(None), |object| Err(StateError::Occupied { bucket: self.bucket.clone(), object })),
                    (Err(current), Err(previous)) => Err(StateError::Independent(nev![current, previous])),
                    (Err(source), _) | (_, Err(source)) => Err(source),
                }
            }
        }
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<String>, StateError> {
        let pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send().try_collect().await;
        let pages = pages.map_err(|failure| self.failure(Method::GET, prefix, failure))?;
        Ok(pages.into_iter().flat_map(|page| page.contents.into_iter().flatten()).filter_map(|content| content.key).collect())
    }

    fn tag(&self, object: &str, tag: Option<String>) -> Result<String, StateError> {
        tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| StateError::Untagged { bucket: self.bucket.clone(), object: object.to_owned() })
    }

    fn held(&self, unit: StateUnit, holder: Holder) -> StateError { StateError::Held { backend: self.backend.clone(), unit, holder: Box::new(holder) } }

    fn broken_history(&self, object: String) -> StateError { StateError::History { bucket: self.bucket.clone(), object } }

    fn changed(&self, unit: StateUnit) -> StateError { StateError::Changed { backend: self.backend.clone(), unit } }

    pub(crate) fn location(&self, unit: &StateUnit) -> StateLocation { StateLocation::Object { bucket: self.bucket.clone(), object: object(&self.backend, unit) } }

    fn failure<E>(&self, method: Method, object: &str, error: SdkError<E, HttpResponse>) -> StateError
    where aws_sdk_s3::Error: From<E> {
        let (bucket, object) = (self.bucket.clone(), object.to_owned());
        match error {
            SdkError::ServiceError(context) => {
                let body = String::from_utf8_lossy(context.raw().body().bytes().unwrap_or_default()).into_owned();
                StateError::Answered { bucket, method, object, status: context.raw().status().into(), body }
            }
            unanswered => StateError::Exchanged { bucket, method, object, source: Box::new(unanswered.map_service_error(aws_sdk_s3::Error::from)) },
        }
    }
}

impl Lock<'_> {
    pub async fn seal(&mut self, kind: ObjectKind, root: &Identity, bytes: &[u8]) -> Result<(), StateError> { self.save(root, [(kind, bytes)]).await }

    pub(crate) fn state(&self, root: &Identity) -> Result<Option<Vec<u8>>, StateError> {
        self.stored.record.state.as_ref().map(|sealed| decrypt(root, &object(&self.store.backend, &self.unit), ObjectKind::State, sealed.as_bytes())).transpose()
    }

    pub(crate) async fn save<'data>(&mut self, root: &Identity, objects: impl IntoIterator<Item = (ObjectKind, &'data [u8])>) -> Result<(), StateError> {
        self.resume().await?;
        self.stored.record.claim.is_some().ok_or_else(|| self.store.changed(self.unit.clone()))?;
        let mut record = self.stored.record.clone();
        let recipient = root.to_public();
        for (kind, bytes) in objects {
            let sealed = BASE64_STANDARD.encode(age::encrypt(&recipient, bytes)?);
            match kind {
                ObjectKind::State => record.state = Some(sealed),
                ObjectKind::Credentials => record.credentials = Some(sealed),
                ObjectKind::History(revision) => {
                    let key = revision.object(&self.store.backend, &self.unit);
                    let previous = self.store.history(&self.unit, record.history, Some(revision)).await?;
                    if previous.iter().any(|prior| prior.id == revision.id) || self.store.link(&key).await?.is_some() {
                        return Err(StateError::Recorded { revision });
                    }
                    record.archive = Some(Archived { revision, sealed });
                }
            }
        }
        self.stage(record);
        self.resume().await
    }

    pub async fn release(&mut self) -> Result<(), StateError> {
        self.settle().await?;
        let mut record = self.stored.record.clone();
        if record.claim.take().is_none() {
            return Ok(());
        }
        self.stage(record);
        self.settle().await
    }

    pub async fn resume(&mut self) -> Result<(), StateError> {
        self.settle().await?;
        if let Some(archive) = &self.stored.record.archive {
            let link = Link { revision: archive.revision, previous: self.stored.record.history };
            let metadata = serde_json::to_string(&link).map_err(io::Error::from)?;
            let key = archive.revision.object(&self.store.backend, &self.unit);
            let bytes = BASE64_STANDARD.decode(&archive.sealed).map_err(|source| StateError::Ciphertext { object: key.clone(), source })?;
            self.store.write(&key, &bytes, None, Some(&metadata)).await?.ok_or(StateError::Recorded { revision: archive.revision })?;
            let mut record = self.stored.record.clone();
            record.history = Some(archive.revision);
            record.archive = None;
            self.stage(record);
            self.settle().await?;
        }
        Ok(())
    }

    fn stage(&mut self, mut record: Unit) {
        record.version = Uuid::new_v4();
        self.writing = Some(record);
    }

    async fn settle(&mut self) -> Result<(), StateError> {
        if let Some(record) = self.writing.as_ref() {
            let tag = self.store.put(&self.unit, record, Some(&self.stored.tag)).await?.ok_or_else(|| self.store.changed(self.unit.clone()))?;
            if let Some(settled) = self.writing.take() {
                self.stored = Stored { tag, record: settled };
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &StateUnit) -> String { format!("{backend}/{unit}/state") }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }

fn decrypt(root: &Identity, key: &str, kind: ObjectKind, text: &[u8]) -> Result<Vec<u8>, StateError> {
    let object = || format!("{key} ({kind})");
    let bytes = BASE64_STANDARD.decode(text).map_err(|source| StateError::Ciphertext { object: object(), source })?;
    age::decrypt(root, &bytes).map_err(|source| StateError::Sealed { object: object(), source })
}
