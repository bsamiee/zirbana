use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::ByteStream;
use http::{Method, StatusCode};
use nonempty_collections::nev;
use secrecy::{ExposeSecret, SecretBox};
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana_document::names::Name;
use zirbana_document::wire::read;

use crate::error::{StateFailure, StateLocation};
use crate::unit::{Holder, Revision, Scope};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum ObjectKind {
    State,
    Credentials,
    #[display("history {_0}")]
    History(Revision),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    revision: Revision,
    previous: Option<Revision>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archived {
    revision: Revision,
    #[serde_as(as = "Base64")]
    sealed: Arc<[u8]>,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    version: Uuid,
    claim: Option<Holder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<Uuid>,
    #[serde_as(as = "Option<Base64>")]
    state: Option<Arc<[u8]>>,
    #[serde_as(as = "Option<Base64>")]
    credentials: Option<Arc<[u8]>>,
    history: Option<Revision>,
    archive: Option<Archived>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    index: Vec<Revision>,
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

#[derive(Debug, Clone)]
pub struct Store {
    backend: Name,
    bucket: String,
    client: Client,
}

#[derive(Debug)]
#[must_use]
pub struct Lock<'store> {
    store: &'store Store,
    unit: Scope,
    owner: Uuid,
    stored: Stored,
    writing: Option<Uuid>,
}

impl Store {
    #[must_use]
    pub fn from_client(backend: Name, bucket: String, client: &Client) -> Self {
        let config = client.config().to_builder().request_checksum_calculation(RequestChecksumCalculation::WhenRequired).response_checksum_validation(ResponseChecksumValidation::WhenRequired).build();
        Self { backend, bucket, client: Client::from_conf(config) }
    }

    // --- [STATE]

    pub async fn lock(&self, unit: Scope, holder: &Holder) -> Result<Lock<'_>, StateFailure> {
        let load = self.get(&unit).await?;
        let (mut record, tag) = load.map_or_else(|| (Unit::default(), None), |Stored { tag, record }| (record, Some(tag)));
        if let Some(held) = record.claim {
            return Err(self.held(unit, held));
        }
        let owner = Uuid::new_v4();
        record.version = owner;
        record.owner = Some(owner);
        record.claim = Some(holder.clone());
        match self.put(&unit, &record, tag.as_deref()).await? {
            Some(tag) => Ok(Lock { store: self, unit, owner, stored: Stored { tag, record }, writing: None }),
            None => match self.get(&unit).await?.and_then(|held| held.record.claim) {
                Some(claim) => Err(self.held(unit, claim)),
                None => Err(self.changed(unit)),
            },
        }
    }

    pub async fn unlock(&self, unit: Scope) -> Result<Option<Holder>, StateFailure> {
        match self.current(&unit).await? {
            Some(Stored { tag, record: mut record @ Unit { claim: Some(_), .. } }) => {
                let claim = record.claim.take();
                record.owner = None;
                record.version = Uuid::new_v4();
                self.put(&unit, &record, Some(&tag)).await?.ok_or_else(|| self.changed(unit))?;
                Ok(claim)
            }
            Some(_) => Ok(None),
            None => self.unlock_legacy(&unit).await,
        }
    }

    pub async fn open(&self, unit: &Scope, kind: ObjectKind, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        match self.get(unit).await? {
            Some(Stored { record, .. }) => match kind {
                ObjectKind::State => self.decrypt(unit, kind, record.state.as_deref(), root),
                ObjectKind::Credentials => self.decrypt(unit, kind, record.credentials.as_deref(), root),
                ObjectKind::History(revision) => self.open_revision(unit, &record, revision, root).await,
            },
            None => Ok(None),
        }
    }

    async fn open_revision(&self, unit: &Scope, record: &Unit, revision: Revision, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        match &record.archive {
            Some(archive) if archive.revision == revision => self.decrypt(unit, ObjectKind::History(revision), Some(&archive.sealed), root),
            _ => {
                let committed = match record.index.as_slice() {
                    [] => self.history(unit, record.history, Some(revision)).await?.last() == Some(&revision),
                    index => index.contains(&revision),
                };
                if committed {
                    let key = revision.object(&self.backend, unit);
                    let stored = self.read_object(&key).await?.ok_or_else(|| self.broken_history(key.clone()))?;
                    let link = self.decode_link(&key, stored.metadata.as_ref())?;
                    (link.revision == revision).ok_or_else(|| self.broken_history(key.clone()))?;
                    root.open(&stored.body).map(Some).map_err(|source| StateFailure::Sealed { object: key, source })
                } else {
                    Ok(None)
                }
            }
        }
    }

    pub async fn revisions(&self, unit: &Scope) -> Result<Vec<Revision>, StateFailure> {
        let Some(Stored { tag: _, record }) = self.get(unit).await? else { return Ok(Vec::new()) };
        self.revisions_of(unit, &record).await
    }

    pub(crate) async fn inspect_record(&self, unit: &Scope, root: &StateKey) -> Result<(Option<Vec<u8>>, Vec<Revision>, Option<Holder>), StateFailure> {
        let Some(Stored { record, .. }) = self.get(unit).await? else { return Ok((None, Vec::new(), None)) };
        let state = self.decrypt(unit, ObjectKind::State, record.state.as_deref(), root)?;
        let revisions = self.revisions_of(unit, &record).await?;
        Ok((state, revisions, record.claim))
    }

    async fn revisions_of(&self, unit: &Scope, record: &Unit) -> Result<Vec<Revision>, StateFailure> {
        let committed = match record.index.as_slice() {
            [] => self.history(unit, record.history, None).await?,
            index => index.iter().rev().copied().collect(),
        };
        Ok(record.archive.iter().map(|archive| archive.revision).chain(committed).collect())
    }

    async fn history(&self, unit: &Scope, mut next: Option<Revision>, until: Option<Revision>) -> Result<Vec<Revision>, StateFailure> {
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

    async fn put(&self, unit: &Scope, record: &Unit, tag: Option<&str>) -> Result<Option<String>, StateFailure> {
        let body = serde_json::to_vec(record)?;
        self.write(&object(&self.backend, unit), &body, tag, None).await
    }

    async fn write(&self, key: &str, body: &[u8], tag: Option<&str>, link: Option<&str>) -> Result<Option<String>, StateFailure> {
        let put = self.client.put_object().bucket(&self.bucket).key(key).body(ByteStream::from(body.to_vec()));
        let put = match link {
            Some(link) => put.metadata(HISTORY_LINK, link),
            None => put,
        };
        let put = match tag {
            Some(tag) => put.if_match(tag),
            None => put.if_none_match("*"),
        };
        let (conflict, uncertain) = match put.customize().config_override(aws_sdk_s3::Config::builder().retry_config(RetryConfig::disabled())).send().await {
            Ok(written) => match self.tag(key, written.e_tag) {
                Ok(written_tag) => return Ok(Some(written_tag)),
                Err(untagged) => (false, untagged),
            },
            Err(failure) if status(&failure) == Some(StatusCode::NOT_IMPLEMENTED) => return Err(StateFailure::Unconditional { bucket: self.bucket.clone() }),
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

    async fn read_object(&self, object: &str) -> Result<Option<ReadObject>, StateFailure> {
        match self.client.get_object().bucket(&self.bucket).key(object).send().await {
            Ok(answer) => {
                let body = answer.body.collect().await.map_err(|source| StateFailure::Broken { bucket: self.bucket.clone(), object: object.to_owned(), source })?;
                Ok(Some(ReadObject { tag: answer.e_tag, body: body.into_bytes().to_vec(), metadata: answer.metadata }))
            }
            Err(failure) if failure.as_service_error().is_some_and(GetObjectError::is_no_such_key) => Ok(None),
            Err(failure) => Err(self.failure(Method::GET, object, failure)),
        }
    }

    async fn link(&self, object: &str) -> Result<Option<Link>, StateFailure> {
        match self.client.head_object().bucket(&self.bucket).key(object).send().await {
            Ok(answer) => self.decode_link(object, answer.metadata()).map(Some),
            Err(failure) if status(&failure) == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(failure) => Err(self.failure(Method::HEAD, object, failure)),
        }
    }

    fn decode_link(&self, object: &str, metadata: Option<&HashMap<String, String>>) -> Result<Link, StateFailure> {
        let link = metadata.and_then(|metadata| metadata.get(HISTORY_LINK)).ok_or_else(|| self.broken_history(object.to_owned()))?;
        read(link.as_bytes()).map_err(|source| StateFailure::Unread { at: self.object_location(object.to_owned()), source })
    }

    async fn current(&self, unit: &Scope) -> Result<Option<Stored>, StateFailure> {
        let key = object(&self.backend, unit);
        match self.read_object(&key).await? {
            Some(answer) => {
                let tag = self.tag(&key, answer.tag)?;
                let at = self.object_location(key);
                let record = read(&answer.body).map_err(|source| StateFailure::Unread { at, source })?;
                Ok(Some(Stored { tag, record }))
            }
            None => Ok(None),
        }
    }

    async fn get(&self, unit: &Scope) -> Result<Option<Stored>, StateFailure> {
        match self.current(unit).await? {
            Some(current) => Ok(Some(current)),
            None => self.absent(unit).await,
        }
    }

    async fn absent(&self, unit: &Scope) -> Result<Option<Stored>, StateFailure> {
        let key = object(&self.backend, unit);
        let prefix = self.unit_prefix(unit);
        let history = self.legacy_history_prefix(unit);
        let current = self.foreign(&prefix, |other| other != key);
        let earlier = self.foreign(&history, |_| true);
        match tokio::join!(current, earlier) {
            (Ok(current), Ok(previous)) => current.or(previous).map_or_else(|| Ok(None), |object| Err(self.occupied(object))),
            (Err(current), Err(previous)) => Err(StateFailure::Independent(nev![current, previous])),
            (Err(source), _) | (_, Err(source)) => Err(source),
        }
    }

    async fn foreign(&self, prefix: &str, conflicts: impl Fn(&str) -> bool) -> Result<Option<String>, StateFailure> {
        let mut pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send();
        while let Some(page) = pages.try_next().await.map_err(|failure| self.failure(Method::GET, prefix, failure))? {
            if let Some(found) = page.contents.into_iter().flatten().filter_map(|entry| entry.key).find(|key| conflicts(key)) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StateFailure> {
        let pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send().try_collect().await;
        let pages = pages.map_err(|failure| self.failure(Method::GET, prefix, failure))?;
        Ok(pages.into_iter().flat_map(|page| page.contents.into_iter().flatten()).filter_map(|content| content.key).collect())
    }

    fn tag(&self, object: &str, tag: Option<String>) -> Result<String, StateFailure> {
        tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| StateFailure::Untagged { bucket: self.bucket.clone(), object: object.to_owned() })
    }

    fn held(&self, unit: Scope, holder: Holder) -> StateFailure { StateFailure::Held { backend: self.backend.clone(), unit, holder: Box::new(holder) } }

    fn broken_history(&self, object: String) -> StateFailure { StateFailure::History { bucket: self.bucket.clone(), object } }

    fn occupied(&self, object: String) -> StateFailure { StateFailure::Occupied { bucket: self.bucket.clone(), object } }

    fn changed(&self, unit: Scope) -> StateFailure { StateFailure::Changed { backend: self.backend.clone(), unit } }

    pub(crate) fn location(&self, unit: &Scope) -> StateLocation { self.object_location(object(&self.backend, unit)) }

    pub(crate) fn history_location(&self, unit: &Scope, revision: Revision) -> StateLocation { self.object_location(revision.object(&self.backend, unit)) }

    fn object_location(&self, object: String) -> StateLocation { StateLocation::Object { bucket: self.bucket.clone(), object } }

    fn decrypt(&self, unit: &Scope, kind: ObjectKind, bytes: Option<&[u8]>, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        bytes.map(|bytes| root.open(bytes).map_err(|source| StateFailure::Sealed { object: format!("{} ({kind})", object(&self.backend, unit)), source })).transpose()
    }

    fn failure<E>(&self, method: Method, object: &str, error: SdkError<E, HttpResponse>) -> StateFailure
    where aws_sdk_s3::Error: From<E> {
        let (bucket, object) = (self.bucket.clone(), object.to_owned());
        match error {
            SdkError::ServiceError(context) => {
                let body = String::from_utf8_lossy(context.raw().body().bytes().unwrap_or_default()).into_owned();
                StateFailure::Answered {
                    bucket,
                    method,
                    object,
                    status: context.raw().status().into(),
                    body,
                    source: Box::new(SdkError::ServiceError(context).map_service_error(aws_sdk_s3::Error::from)),
                }
            }
            unanswered => StateFailure::Exchanged { bucket, method, object, source: Box::new(unanswered.map_service_error(aws_sdk_s3::Error::from)) },
        }
    }
}

impl Lock<'_> {
    pub(crate) fn location(&self) -> StateLocation { self.store.location(&self.unit) }

    pub(crate) async fn current(&mut self) -> Result<(), StateFailure> {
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

    pub async fn seal(&mut self, kind: ObjectKind, root: &StateKey, bytes: &[u8]) -> Result<(), StateFailure> { self.publish(root, bytes, kind, None).await }

    pub(crate) fn state(&self, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.store.decrypt(&self.unit, ObjectKind::State, self.stored.record.state.as_deref(), root) }

    pub(crate) async fn save(&mut self, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateFailure> { self.publish(root, bytes, ObjectKind::State, revision).await }

    async fn publish(&mut self, root: &StateKey, bytes: &[u8], kind: ObjectKind, snapshot: Option<Revision>) -> Result<(), StateFailure> {
        self.resume().await?;
        let mut record = self.stored.record.clone();
        let sealed = Arc::<[u8]>::from(root.seal(bytes)?);
        let history = match kind {
            ObjectKind::History(revision) => Some(revision),
            ObjectKind::State | ObjectKind::Credentials => snapshot,
        };
        if let Some(revision) = history {
            let key = revision.object(&self.store.backend, &self.unit);
            let recorded = record.index.iter().any(|prior| prior.id == revision.id) || record.history.is_some_and(|prior| prior.id == revision.id);
            (!recorded && self.store.link(&key).await?.is_none()).ok_or(StateFailure::Recorded { revision })?;
            record.archive = Some(Archived { revision, sealed: Arc::clone(&sealed) });
        }
        match kind {
            ObjectKind::State => record.state = Some(sealed),
            ObjectKind::Credentials => record.credentials = Some(sealed),
            ObjectKind::History(_) => (),
        }
        self.commit(record).await?;
        self.resume().await
    }

    pub async fn rekey(&mut self, current: &StateKey, next: &StateKey) -> Result<(), StateFailure> {
        self.resume().await?;
        let mut record = self.stored.record.clone();
        let reseal = |kind, bytes: Option<&[u8]>| {
            self.store
                .decrypt(&self.unit, kind, bytes, current)?
                .map(|bytes| {
                    let bytes = SecretBox::new(bytes.into_boxed_slice());
                    next.seal(bytes.expose_secret()).map(Arc::from).map_err(StateFailure::from)
                })
                .transpose()
        };
        record.state = reseal(ObjectKind::State, record.state.as_deref())?;
        record.credentials = reseal(ObjectKind::Credentials, record.credentials.as_deref())?;
        if record == self.stored.record { self.current().await } else { self.commit(record).await }
    }

    pub async fn release(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        let mut record = self.stored.record.clone();
        if record.claim.take().is_none() {
            return Ok(());
        }
        record.owner = None;
        self.commit(record).await
    }

    pub(crate) async fn resume(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        (self.stored.record.owner == Some(self.owner)).ok_or_else(|| self.store.changed(self.unit.clone()))?;
        if let Some(archive) = &self.stored.record.archive {
            let link = Link { revision: archive.revision, previous: self.stored.record.history };
            let metadata = serde_json::to_string(&link)?;
            let key = archive.revision.object(&self.store.backend, &self.unit);
            let mut record = self.stored.record.clone();
            if record.index.is_empty() {
                record.index = self.store.history(&self.unit, record.history, None).await?.into_iter().rev().collect();
            }
            self.store.write(&key, &archive.sealed, None, Some(&metadata)).await?.ok_or(StateFailure::Recorded { revision: archive.revision })?;
            record.index.push(archive.revision);
            record.history = Some(archive.revision);
            record.archive = None;
            self.commit(record).await?;
        }
        Ok(())
    }

    async fn commit(&mut self, mut record: Unit) -> Result<(), StateFailure> {
        record.version = Uuid::new_v4();
        self.writing = Some(record.version);
        let written = self.store.put(&self.unit, &record, Some(&self.stored.tag)).await;
        self.writing = written.as_ref().err().filter(|source| source.write_uncertain()).map(|_| record.version);
        let tag = written?.ok_or_else(|| self.store.changed(self.unit.clone()))?;
        self.stored = Stored { tag, record };
        Ok(())
    }

    pub(crate) async fn refresh(&mut self) -> Result<(), StateFailure> {
        let Some(version) = self.writing else { return Ok(()) };
        let current = self.store.current(&self.unit).await?.ok_or_else(|| self.store.changed(self.unit.clone()))?;
        (current.record.version == version || current.record.owner == Some(self.owner)).ok_or_else(|| self.store.changed(self.unit.clone()))?;
        self.stored = current;
        self.writing = None;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &Scope) -> String { format!("{backend}/{unit}/state") }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod key;
pub mod legacy;

pub use key::StateKey;
