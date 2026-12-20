use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::interceptors::InterceptorContext;
use aws_sdk_s3::config::retry::{ClassifyRetry, RetryAction};
use aws_sdk_s3::config::{RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::operation::head_object::{HeadObjectError, HeadObjectOutput};
use aws_sdk_s3::primitives::ByteStream;
use http::{Method, StatusCode};
use nonempty_collections::nev;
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    revision: Revision,
    previous: Option<Revision>,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archived {
    revision: Revision,
    #[serde_as(as = "Base64")]
    sealed: Arc<[u8]>,
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

impl Unit {
    fn sealed(&self, kind: ObjectKind) -> Option<&[u8]> {
        match kind {
            ObjectKind::State => self.state.as_deref(),
            ObjectKind::Credentials => self.credentials.as_deref(),
            ObjectKind::History(revision) => self.archive.as_ref().filter(|archive| archive.revision == revision).map(|archive| archive.sealed.as_ref()),
        }
    }
}

#[derive(Debug)]
struct Stored {
    tag: String,
    record: Unit,
}

struct Object {
    tag: String,
    body: Vec<u8>,
    link: Option<String>,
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

#[derive(Debug)]
struct Contention;

impl ClassifyRetry for Contention {
    fn classify_retry(&self, context: &InterceptorContext) -> RetryAction {
        match context.response().map(|answer| StatusCode::from(answer.status())) {
            Some(StatusCode::CONFLICT) => RetryAction::transient_error(),
            _ => RetryAction::NoActionIndicated,
        }
    }

    fn name(&self) -> &'static str { stringify!(Contention) }
}

impl Store {
    #[must_use]
    pub fn from_client(backend: Name, bucket: String, client: &Client) -> Self {
        let config = client
            .config()
            .to_builder()
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_classifier(Contention)
            .build();
        Self { backend, bucket, client: Client::from_conf(config) }
    }

    // --- [CLAIMS]

    pub async fn lock(&self, unit: Scope, holder: &Holder) -> Result<Lock<'_>, StateFailure> {
        let owner = Uuid::new_v4();
        loop {
            let (tag, record) = self.get(&unit).await?;
            let claimed = match record.claim {
                Some(held) => return Err(self.held(&unit, held)),
                None => Unit { version: Uuid::new_v4(), claim: Some(holder.clone()), owner: Some(owner), ..record },
            };
            if let Some(stored) = self.put(&unit, tag.as_deref(), claimed).await? {
                return Ok(Lock { store: self, unit, owner, stored, writing: None });
            }
        }
    }

    pub async fn unlock(&self, unit: Scope) -> Result<Option<Holder>, StateFailure> {
        let Some(mut found) = self.current(&unit).await? else { return self.unlock_legacy(&unit).await };
        let Some(claim) = found.record.claim.clone() else { return Ok(None) };
        let owner = found.record.owner;
        let mut attempted = found.tag.clone();
        loop {
            let free = Unit { version: Uuid::new_v4(), claim: None, owner: None, ..found.record };
            if self.put(&unit, Some(&found.tag), free).await?.is_some() {
                return Ok(Some(claim));
            }
            found = match self.current(&unit).await? {
                Some(next) if next.record.owner == owner && next.record.claim.as_ref() == Some(&claim) && next.tag != attempted => {
                    attempted.clone_from(&next.tag);
                    next
                }
                _ => return Err(self.changed(&unit)),
            };
        }
    }

    async fn confirm(&self, unit: &Scope, (key, tag): (&str, &str)) -> Result<(), StateFailure> {
        self.head(key).await?.filter(|found| found.e_tag() == Some(tag)).map(drop).ok_or_else(|| self.changed(unit))
    }

    // --- [RECORDS]

    pub async fn open(&self, unit: &Scope, kind: ObjectKind, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        let (_, record) = self.get(unit).await?;
        match (self.inline(unit, &record, kind, root)?, kind) {
            (None, ObjectKind::History(revision)) if self.contains_revision(unit, &record, revision).await? => {
                let (key, found) = self.snapshot(unit, revision).await?;
                root.open(&key, &found.body).map(Some)
            }
            (opened, _) => Ok(opened),
        }
    }

    pub async fn revisions(&self, unit: &Scope) -> Result<Vec<Revision>, StateFailure> { self.listed(unit, &self.get(unit).await?.1).await }

    pub(crate) async fn inspect_record(&self, unit: &Scope, root: &StateKey) -> Result<(Option<Vec<u8>>, Vec<Revision>, Option<Holder>), StateFailure> {
        let (_, record) = self.get(unit).await?;
        Ok((self.inline(unit, &record, ObjectKind::State, root)?, self.listed(unit, &record).await?, record.claim))
    }

    fn inline(&self, unit: &Scope, record: &Unit, kind: ObjectKind, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        record.sealed(kind).map(|sealed| root.open(&self.label(unit, kind), sealed)).transpose()
    }

    fn label(&self, unit: &Scope, kind: ObjectKind) -> String { format!("{} ({kind})", object(&self.backend, unit)) }

    // --- [HISTORY]

    async fn contains_revision(&self, unit: &Scope, record: &Unit, revision: Revision) -> Result<bool, StateFailure> {
        match record.index.as_slice() {
            [] => Ok(self.walk(unit, record.history, Some(revision)).await?.last() == Some(&revision)),
            index => Ok(index.contains(&revision)),
        }
    }

    async fn listed(&self, unit: &Scope, record: &Unit) -> Result<Vec<Revision>, StateFailure> {
        let mut revisions = self.committed(unit, record).await?;
        revisions.extend(record.archive.iter().map(|archive| archive.revision));
        revisions.reverse();
        Ok(revisions)
    }

    async fn committed(&self, unit: &Scope, record: &Unit) -> Result<Vec<Revision>, StateFailure> {
        match record.index.as_slice() {
            [] => {
                let mut found = self.walk(unit, record.history, None).await?;
                found.reverse();
                Ok(found)
            }
            index => Ok(index.to_vec()),
        }
    }

    async fn walk(&self, unit: &Scope, mut next: Option<Revision>, until: Option<Revision>) -> Result<Vec<Revision>, StateFailure> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(revision) = next {
            let key = revision.object(&self.backend, unit);
            seen.insert(revision.id).ok_or_else(|| self.broken(&key))?;
            let link = self.head(&key).await?.and_then(|entry| linked(entry.metadata));
            let link = self.link(&key, revision, link.as_deref())?;
            found.push(revision);
            if Some(revision) == until {
                break;
            }
            next = link.previous;
        }
        Ok(found)
    }

    async fn snapshot(&self, unit: &Scope, revision: Revision) -> Result<(String, Object), StateFailure> {
        let key = revision.object(&self.backend, unit);
        let found = self.fetch(&key).await?.ok_or_else(|| self.broken(&key))?;
        self.link(&key, revision, found.link.as_deref()).map(|_| (key, found))
    }

    async fn archive(&self, unit: &Scope, link: Link, sealed: &[u8], claim: (&str, &str)) -> Result<(), StateFailure> {
        let key = link.revision.object(&self.backend, unit);
        let text = serde_json::to_string(&link)?;
        let mut tag = None;
        while self.write(&key, sealed, tag.as_deref(), Some(&text)).await?.is_none() {
            tag = self.fetch(&key).await?.map(|staged| staged.tag);
            self.confirm(unit, claim).await?;
        }
        Ok(())
    }

    fn link(&self, key: &str, revision: Revision, text: Option<&str>) -> Result<Link, StateFailure> {
        let link: Link = read(text.ok_or_else(|| self.broken(key))?.as_bytes()).map_err(|source| StateFailure::Unread { at: self.at(key), source })?;
        (link.revision == revision).ok_or_else(|| self.broken(key)).map(|()| link)
    }

    // --- [CALLS]

    async fn put(&self, unit: &Scope, tag: Option<&str>, record: Unit) -> Result<Option<Stored>, StateFailure> {
        let written = self.write(&object(&self.backend, unit), &serde_json::to_vec(&record)?, tag, None).await?;
        Ok(written.map(|current| Stored { tag: current, record }))
    }

    async fn write(&self, key: &str, body: &[u8], tag: Option<&str>, link: Option<&str>) -> Result<Option<String>, StateFailure> {
        let sent = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .set_if_match(tag.map(str::to_owned))
            .set_if_none_match(tag.is_none().then(|| "*".to_owned()))
            .set_metadata(link.map(|link| HashMap::from([(HISTORY_LINK.to_owned(), link.to_owned())])))
            .body(ByteStream::from(body.to_vec()))
            .send()
            .await;
        let failed = match sent {
            Ok(written) => match self.tag(key, written.e_tag) {
                Ok(written) => return Ok(Some(written)),
                Err(untagged) => untagged,
            },
            Err(failure) if status(&failure) == Some(StatusCode::NOT_IMPLEMENTED) => return Err(StateFailure::Unconditional { bucket: self.bucket.clone() }),
            Err(failure) => {
                let raced = matches!(status(&failure), Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED))
                    || tag.is_some()
                        && status(&failure) == Some(StatusCode::NOT_FOUND)
                        && matches!(failure.as_service_error().and_then(ProvideErrorMetadata::code), Some("NoSuchKey" | "NotFound"));
                let failed = self.failure(Method::PUT, key, failure);
                if !raced && !failed.write_uncertain() {
                    return Err(failed);
                }
                failed
            }
        };
        match self.fetch(key).await {
            Ok(Some(found)) if found.body == body && found.link.as_deref() == link => Ok(Some(found.tag)),
            Ok(found) if found.as_ref().map(|found| found.tag.as_str()) != tag => Ok(None),
            Ok(_) => Err(failed),
            Err(unread) => Err(StateFailure::Independent(nev![failed, unread])),
        }
    }

    async fn fetch(&self, key: &str) -> Result<Option<Object>, StateFailure> {
        match self.client.get_object().bucket(&self.bucket).key(key).send().await {
            Ok(answer) => {
                let tag = self.tag(key, answer.e_tag)?;
                let body = answer.body.collect().await.map_err(|source| StateFailure::Broken { bucket: self.bucket.clone(), object: key.to_owned(), source })?;
                Ok(Some(Object { tag, body: body.to_vec(), link: linked(answer.metadata) }))
            }
            Err(failure) if failure.as_service_error().is_some_and(GetObjectError::is_no_such_key) => Ok(None),
            Err(failure) => Err(self.failure(Method::GET, key, failure)),
        }
    }

    async fn head(&self, key: &str) -> Result<Option<HeadObjectOutput>, StateFailure> {
        match self.client.head_object().bucket(&self.bucket).key(key).send().await {
            Ok(answer) => Ok(Some(answer)),
            Err(failure) if failure.as_service_error().is_some_and(HeadObjectError::is_not_found) => Ok(None),
            Err(failure) => Err(self.failure(Method::HEAD, key, failure)),
        }
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, StateFailure> {
        let pages = self.client.list_objects_v2().bucket(&self.bucket).prefix(prefix).into_paginator().send().try_collect().await;
        let pages = pages.map_err(|failure| self.failure(Method::GET, prefix, failure))?;
        Ok(pages.into_iter().flat_map(|page| page.contents.unwrap_or_default()).filter_map(|entry| entry.key).collect())
    }

    async fn get(&self, unit: &Scope) -> Result<(Option<String>, Unit), StateFailure> {
        match self.current(unit).await? {
            Some(Stored { tag, record }) => Ok((Some(tag), record)),
            None => self.vacant(unit).await.map(|()| Default::default()),
        }
    }

    async fn current(&self, unit: &Scope) -> Result<Option<Stored>, StateFailure> {
        let Some(Object { tag, body, .. }) = self.fetch(&object(&self.backend, unit)).await? else { return Ok(None) };
        read(&body).map(|record| Some(Stored { tag, record })).map_err(|source| StateFailure::Unread { at: self.location(unit), source })
    }

    async fn vacant(&self, unit: &Scope) -> Result<(), StateFailure> {
        let (key, prefix, earlier) = (object(&self.backend, unit), self.unit_prefix(unit), self.legacy_history_prefix(unit));
        match tokio::join!(self.keys(&prefix), self.keys(&earlier)) {
            (Ok(found), Ok(earlier)) => found.into_iter().chain(earlier).find(|found| *found != key).map_or(Ok(()), |object| Err(self.occupied(object))),
            (Err(found), Err(earlier)) => Err(StateFailure::Independent(nev![found, earlier])),
            (Err(source), _) | (_, Err(source)) => Err(source),
        }
    }

    // --- [EVIDENCE]

    fn tag(&self, key: &str, tag: Option<String>) -> Result<String, StateFailure> {
        tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| StateFailure::Untagged { bucket: self.bucket.clone(), object: key.to_owned() })
    }

    fn held(&self, unit: &Scope, holder: Holder) -> StateFailure { StateFailure::Held { backend: self.backend.clone(), unit: unit.clone(), holder: Box::new(holder) } }

    fn changed(&self, unit: &Scope) -> StateFailure { StateFailure::Changed { backend: self.backend.clone(), unit: unit.clone() } }

    fn occupied(&self, object: String) -> StateFailure { StateFailure::Occupied { bucket: self.bucket.clone(), object } }

    fn broken(&self, key: &str) -> StateFailure { StateFailure::History { bucket: self.bucket.clone(), object: key.to_owned() } }

    fn at(&self, key: &str) -> StateLocation { StateLocation::Object { bucket: self.bucket.clone(), object: key.to_owned() } }

    pub(crate) fn location(&self, unit: &Scope) -> StateLocation { self.at(&object(&self.backend, unit)) }

    pub(crate) fn history_location(&self, unit: &Scope, revision: Revision) -> StateLocation { self.at(&revision.object(&self.backend, unit)) }

    fn failure<E>(&self, method: Method, key: &str, error: SdkError<E, HttpResponse>) -> StateFailure
    where aws_sdk_s3::Error: From<E> {
        let (bucket, object) = (self.bucket.clone(), key.to_owned());
        let answer = match &error {
            SdkError::ServiceError(context) => Some((context.raw().status().into(), String::from_utf8_lossy(context.raw().body().bytes().unwrap_or_default()).into_owned())),
            _ => None,
        };
        let source = Box::new(error.map_service_error(aws_sdk_s3::Error::from));
        match answer {
            Some((status, body)) => StateFailure::Answered { bucket, method, object, status, body, source },
            None => StateFailure::Exchanged { bucket, method, object, source },
        }
    }
}

impl Lock<'_> {
    pub(crate) fn location(&self) -> StateLocation { self.store.location(&self.unit) }

    pub(crate) fn state(&self, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.store.inline(&self.unit, &self.stored.record, ObjectKind::State, root) }

    fn ensure_held(&self) -> Result<(), StateFailure> {
        (self.stored.record.owner == Some(self.owner) && self.stored.record.claim.is_some()).ok_or_else(|| self.store.changed(&self.unit))
    }

    pub(crate) async fn current(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.ensure_held()?;
        self.store.confirm(&self.unit, (&object(&self.store.backend, &self.unit), &self.stored.tag)).await
    }

    pub async fn seal(&mut self, kind: ObjectKind, root: &StateKey, bytes: &[u8]) -> Result<(), StateFailure> {
        let revision = match kind {
            ObjectKind::History(revision) => Some(revision),
            ObjectKind::State | ObjectKind::Credentials => None,
        };
        self.publish(kind, root, bytes, revision).await
    }

    pub(crate) async fn save(&mut self, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateFailure> { self.publish(ObjectKind::State, root, bytes, revision).await }

    async fn publish(&mut self, kind: ObjectKind, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateFailure> {
        self.resume().await?;
        let sealed = root.seal(bytes)?;
        let record = self.stored.record.clone();
        let record = match revision {
            Some(revision) => {
                let index = self.store.committed(&self.unit, &record).await?;
                (!index.iter().any(|prior| prior.id == revision.id)).ok_or(StateFailure::Recorded { revision })?;
                Unit { archive: Some(Archived { revision, sealed: Arc::clone(&sealed) }), index, ..record }
            }
            None => record,
        };
        self.commit(match kind {
            ObjectKind::State => Unit { state: Some(sealed), ..record },
            ObjectKind::Credentials => Unit { credentials: Some(sealed), ..record },
            ObjectKind::History(_) => record,
        })
        .await?;
        self.resume().await
    }

    pub async fn rekey(&mut self, root: &StateKey) -> Result<(), StateFailure> {
        self.resume().await?;
        let index = self.store.committed(&self.unit, &self.stored.record).await?;
        for revision in &index {
            let (key, found) = self.store.snapshot(&self.unit, *revision).await?;
            if let Some(sealed) = root.reseal(&key, &found.body)? {
                self.current().await?;
                self.store.write(&key, &sealed, Some(&found.tag), found.link.as_deref()).await?.ok_or_else(|| self.store.changed(&self.unit))?;
            }
        }
        let record = self.stored.record.clone();
        let reseal = |kind| record.sealed(kind).map_or(Ok(None), |sealed| root.reseal(&self.store.label(&self.unit, kind), sealed));
        match (reseal(ObjectKind::State)?, reseal(ObjectKind::Credentials)?) {
            (None, None) => self.current().await,
            (state, credentials) => self.commit(Unit { state: state.or(record.state), credentials: credentials.or(record.credentials), index, ..record }).await,
        }
    }

    pub async fn release(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        let mut attempted = self.stored.tag.clone();
        loop {
            let record = self.stored.record.clone();
            if record.claim.is_none() {
                return Ok(());
            }
            match self.commit(Unit { claim: None, owner: None, ..record }).await {
                Ok(()) => return Ok(()),
                Err(StateFailure::Changed { .. }) => match self.store.current(&self.unit).await? {
                    Some(current)
                        if current.record.owner == Some(self.owner)
                            && current.record.claim.is_some()
                            && current.record.version != self.stored.record.version
                            && current.tag != attempted =>
                    {
                        attempted.clone_from(&current.tag);
                        self.stored = current;
                    }
                    _ => return Err(self.store.changed(&self.unit)),
                },
                Err(source) => return Err(source),
            }
        }
    }

    pub(crate) async fn resume(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.ensure_held()?;
        if let Some(Archived { revision, sealed }) = self.stored.record.archive.clone() {
            let mut index = self.store.committed(&self.unit, &self.stored.record).await?;
            let link = Link { revision, previous: index.last().copied() };
            self.store.archive(&self.unit, link, &sealed, (&object(&self.store.backend, &self.unit), &self.stored.tag)).await?;
            index.push(revision);
            self.stored.record = Unit { history: Some(revision), archive: None, index, ..self.stored.record.clone() };
        }
        Ok(())
    }

    async fn commit(&mut self, record: Unit) -> Result<(), StateFailure> {
        let version = Uuid::new_v4();
        self.writing = Some(version);
        let written = self.store.put(&self.unit, Some(&self.stored.tag), Unit { version, ..record }).await;
        self.writing = written.as_ref().err().filter(|source| source.write_uncertain()).map(|_| version);
        self.stored = written?.ok_or_else(|| self.store.changed(&self.unit))?;
        Ok(())
    }

    pub(crate) async fn refresh(&mut self) -> Result<(), StateFailure> {
        let Some(version) = self.writing else { return Ok(()) };
        let current = self.store.current(&self.unit).await?.ok_or_else(|| self.store.changed(&self.unit))?;
        (current.record.version == version || current.record.owner == Some(self.owner)).ok_or_else(|| self.store.changed(&self.unit))?;
        self.stored = current;
        self.writing = None;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn object(backend: &Name, unit: &Scope) -> String { format!("{backend}/{unit}/state") }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }

fn linked(metadata: Option<HashMap<String, String>>) -> Option<String> { metadata?.remove(HISTORY_LINK) }


// --- [COMPOSITION] ---------------------------------------------------------------------

mod key;
pub mod legacy;

pub use key::StateKey;
