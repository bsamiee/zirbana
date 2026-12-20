use std::collections::{BTreeSet, HashMap};
use std::io;

use age::{pq, x25519};
use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::ByteStream;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::{Method, StatusCode};
use jiff::Timestamp;
use nonempty_collections::nev;
use semver::Version;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::names::Name;
use zirbana_document::wire::read;
use crate::address::StateUnit;

use crate::error::{StateError, StateLocation};

pub enum StateKey {
    Hybrid(Box<pq::Identity>),
    Classic(x25519::Identity),
}

impl core::str::FromStr for StateKey {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Box::new).map(Self::Hybrid).or_else(|_| value.parse().map(Self::Classic))
    }
}

impl core::fmt::Debug for StateKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str("StateKey") }
}

impl StateKey {
    fn seal(&self, bytes: &[u8]) -> Result<Vec<u8>, age::EncryptError> {
        match self {
            Self::Hybrid(key) => age::encrypt(&key.to_public(), bytes),
            Self::Classic(key) => age::encrypt(&key.to_public(), bytes),
        }
    }

    fn open(&self, bytes: &[u8]) -> Result<Vec<u8>, age::DecryptError> {
        match self {
            Self::Hybrid(key) => age::decrypt(&**key, bytes),
            Self::Classic(key) => age::decrypt(key, bytes),
        }
    }
}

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
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    imported: bool,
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
    writing: Option<Uuid>,
}

impl Store {
    #[must_use]
    pub fn from_client(backend: Name, bucket: String, client: Client) -> Self {
        let config = client
            .config()
            .to_builder()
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
        match self.current(&unit).await? {
            Some(Stored { tag, record: mut record @ Unit { claim: Some(_), .. } }) => {
                let claim = record.claim.take();
                record.version = Uuid::new_v4();
                self.put(&unit, &record, Some(&tag)).await?.ok_or_else(|| self.changed(unit))?;
                Ok(claim)
            }
            Some(_) => Ok(None),
            None => self.unlock_legacy(&unit).await,
        }
    }

    pub async fn open(&self, unit: &StateUnit, kind: ObjectKind, root: &StateKey) -> Result<Option<Vec<u8>>, StateError> {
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
                    return root.open(&read.body).map(Some).map_err(|source| StateError::Sealed { object: archived, source });
                }
                None
            }
        };
        sealed.map(|ciphertext| decrypt(root, &key, kind, ciphertext.as_bytes())).transpose()
    }

    pub async fn revisions(&self, unit: &StateUnit) -> Result<Vec<Revision>, StateError> {
        let Some(Stored { tag: _, record }) = self.get(unit).await? else { return Ok(Vec::new()) };
        self.revisions_of(unit, &record).await
    }

    pub(crate) async fn inspect_record(&self, unit: &StateUnit, root: &StateKey) -> Result<(Option<Vec<u8>>, Vec<Revision>, Option<Holder>), StateError> {
        let Some(Stored { record, .. }) = self.get(unit).await? else { return Ok((None, Vec::new(), None)) };
        let key = object(&self.backend, unit);
        let state = record.state.as_ref().map(|sealed| decrypt(root, &key, ObjectKind::State, sealed.as_bytes())).transpose()?;
        let revisions = self.revisions_of(unit, &record).await?;
        Ok((state, revisions, record.claim))
    }

    async fn revisions_of(&self, unit: &StateUnit, record: &Unit) -> Result<Vec<Revision>, StateError> {
        let committed = self.history(unit, record.history, None).await?;
        Ok(record.archive.iter().map(|archive| archive.revision).chain(committed).collect())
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

    async fn current(&self, unit: &StateUnit) -> Result<Option<Stored>, StateError> {
        let key = object(&self.backend, unit);
        match self.read_object(&key).await? {
            Some(answer) => {
                let tag = self.tag(&key, answer.tag)?;
                let at = StateLocation::Object { bucket: self.bucket.clone(), object: key };
                let record = read(&answer.body).map_err(|source| StateError::Unread { at, source })?;
                Ok(Some(Stored { tag, record }))
            }
            None => Ok(None),
        }
    }

    async fn get(&self, unit: &StateUnit) -> Result<Option<Stored>, StateError> {
        match self.current(unit).await? {
            Some(current) => Ok(Some(current)),
            None => self.absent(unit).await,
        }
    }

    async fn absent(&self, unit: &StateUnit) -> Result<Option<Stored>, StateError> {
        let key = object(&self.backend, unit);
        let prefix = self.unit_prefix(unit);
        let history = self.legacy_history_prefix(unit);
        let current = self.foreign(&prefix, |other| other != key);
        let earlier = self.foreign(&history, |_| true);
        match tokio::join!(current, earlier) {
            (Ok(current), Ok(previous)) => current.or(previous).map_or_else(|| Ok(None), |object| Err(self.occupied(object))),
            (Err(current), Err(previous)) => Err(StateError::Independent(nev![current, previous])),
            (Err(source), _) | (_, Err(source)) => Err(source),
        }
    }

    async fn foreign(&self, prefix: &str, conflicts: impl Fn(&str) -> bool) -> Result<Option<String>, StateError> {
        let mut pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send();
        while let Some(page) = pages.try_next().await.map_err(|failure| self.failure(Method::GET, prefix, failure))? {
            match page.contents.into_iter().flatten().filter_map(|entry| entry.key).find(|key| conflicts(key)) {
                Some(found) => return Ok(Some(found)),
                None => (),
            }
        }
        Ok(None)
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StateError> {
        let pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send().try_collect().await;
        let pages = pages.map_err(|failure| self.failure(Method::GET, prefix, failure))?;
        Ok(pages.into_iter().flat_map(|page| page.contents.into_iter().flatten()).filter_map(|content| content.key).collect())
    }

    fn tag(&self, object: &str, tag: Option<String>) -> Result<String, StateError> {
        tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| StateError::Untagged { bucket: self.bucket.clone(), object: object.to_owned() })
    }

    fn held(&self, unit: StateUnit, holder: Holder) -> StateError { StateError::Held { backend: self.backend.clone(), unit, holder: Box::new(holder) } }

    fn broken_history(&self, object: String) -> StateError { StateError::History { bucket: self.bucket.clone(), object } }

    fn occupied(&self, object: String) -> StateError { StateError::Occupied { bucket: self.bucket.clone(), object } }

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
    pub(crate) async fn current(&mut self) -> Result<(), StateError> {
        self.refresh().await?;
        let key = object(&self.store.backend, &self.unit);
        let observed = self.store.client.head_object().bucket(&self.store.bucket).key(&key).if_match(&self.stored.tag).send().await;
        match observed {
            Ok(answer) if answer.e_tag() == Some(&self.stored.tag) && self.stored.record.claim.is_some() => Ok(()),
            Ok(_) => Err(self.store.changed(self.unit.clone())),
            Err(source) if matches!(status(&source), Some(StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND)) => Err(self.store.changed(self.unit.clone())),
            Err(source) => Err(self.store.failure(Method::HEAD, &key, source)),
        }
    }

    pub async fn seal(&mut self, kind: ObjectKind, root: &StateKey, bytes: &[u8]) -> Result<(), StateError> {
        self.publish(root, bytes, kind, None).await
    }

    pub(crate) fn state(&self, root: &StateKey) -> Result<Option<Vec<u8>>, StateError> {
        self.stored.record.state.as_ref().map(|sealed| decrypt(root, &object(&self.store.backend, &self.unit), ObjectKind::State, sealed.as_bytes())).transpose()
    }

    pub(crate) async fn save(&mut self, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateError> {
        self.publish(root, bytes, ObjectKind::State, revision).await
    }

    async fn publish(&mut self, root: &StateKey, bytes: &[u8], kind: ObjectKind, revision: Option<Revision>) -> Result<(), StateError> {
        self.resume().await?;
        self.stored.record.claim.is_some().ok_or_else(|| self.store.changed(self.unit.clone()))?;
        let mut record = self.stored.record.clone();
        let sealed = BASE64_STANDARD.encode(root.seal(bytes)?);
        let history = match kind {
            ObjectKind::History(revision) => Some(revision),
            ObjectKind::State | ObjectKind::Credentials => revision,
        };
        if let Some(revision) = history {
            let key = revision.object(&self.store.backend, &self.unit);
            (record.history.is_none_or(|prior| prior.id != revision.id) && self.store.link(&key).await?.is_none()).ok_or(StateError::Recorded { revision })?;
            record.archive = Some(Archived { revision, sealed: sealed.clone() });
        }
        match kind {
            ObjectKind::State => record.state = Some(sealed),
            ObjectKind::Credentials => record.credentials = Some(sealed),
            ObjectKind::History(_) => (),
        }
        self.commit(record).await?;
        self.resume().await
    }

    pub async fn release(&mut self) -> Result<(), StateError> {
        self.refresh().await?;
        let mut record = self.stored.record.clone();
        if record.claim.take().is_none() {
            return Ok(());
        }
        self.commit(record).await
    }

    pub async fn resume(&mut self) -> Result<(), StateError> {
        self.refresh().await?;
        if let Some(archive) = &self.stored.record.archive {
            let link = Link { revision: archive.revision, previous: self.stored.record.history };
            let metadata = serde_json::to_string(&link).map_err(io::Error::from)?;
            let key = archive.revision.object(&self.store.backend, &self.unit);
            let bytes = BASE64_STANDARD.decode(&archive.sealed).map_err(|source| StateError::Ciphertext { object: key.clone(), source })?;
            self.store.write(&key, &bytes, None, Some(&metadata)).await?.ok_or(StateError::Recorded { revision: archive.revision })?;
            let mut record = self.stored.record.clone();
            record.history = Some(archive.revision);
            record.archive = None;
            self.commit(record).await?;
        }
        Ok(())
    }

    async fn commit(&mut self, mut record: Unit) -> Result<(), StateError> {
        record.version = Uuid::new_v4();
        self.writing = Some(record.version);
        let tag = self.store.put(&self.unit, &record, Some(&self.stored.tag)).await?.ok_or_else(|| self.store.changed(self.unit.clone()))?;
        self.stored = Stored { tag, record };
        self.writing = None;
        Ok(())
    }

    async fn refresh(&mut self) -> Result<(), StateError> {
        let Some(version) = self.writing else { return Ok(()) };
        let current = self.store.current(&self.unit).await?.ok_or_else(|| self.store.changed(self.unit.clone()))?;
        (current.record.version == version || current.tag == self.stored.tag).ok_or_else(|| self.store.changed(self.unit.clone()))?;
        self.stored = current;
        self.writing = None;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &StateUnit) -> String { format!("{backend}/{unit}/state") }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }

fn decrypt(root: &StateKey, key: &str, kind: ObjectKind, text: &[u8]) -> Result<Vec<u8>, StateError> {
    let object = || format!("{key} ({kind})");
    let bytes = BASE64_STANDARD.decode(text).map_err(|source| StateError::Ciphertext { object: object(), source })?;
    root.open(&bytes).map_err(|source| StateError::Sealed { object: object(), source })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod legacy;
