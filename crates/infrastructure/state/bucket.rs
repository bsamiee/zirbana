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
use zirbana::decoding::read;
use zirbana::names::Name;

use crate::errors::{StateFailure, StateLocation};
use crate::unit::{Holder, Revision, Scope};

mod key;

pub use key::StateKey;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Holding {
    id: Uuid,
    holder: Holder,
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
    claim: Option<Holding>,
    #[serde_as(as = "Option<Base64>")]
    state: Option<Arc<[u8]>>,
    archive: Option<Archived>,
    history: Vec<Revision>,
}

#[derive(Debug)]
struct Stored {
    tag: String,
    record: Unit,
}

struct Object {
    tag: String,
    body: Vec<u8>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Store {
    backend: Name,
    bucket: String,
    client: Client,
}

#[derive(Debug)]
#[must_use]
pub(crate) struct Lock<'store> {
    store: &'store Store,
    unit: Scope,
    id: Uuid,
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

    pub(crate) async fn lock(&self, unit: Scope, holder: &Holder) -> Result<Lock<'_>, StateFailure> {
        let id = Uuid::new_v4();
        loop {
            let (tag, record) = self.get(&unit).await?;
            let claimed = match record.claim {
                Some(held) => return Err(StateFailure::Held { backend: self.backend.clone(), unit, holder: Box::new(held.holder) }),
                None => Unit { version: Uuid::new_v4(), claim: Some(Holding { id, holder: holder.clone() }), ..record },
            };
            if let Some(stored) = self.put(&unit, tag.as_deref(), claimed).await? {
                return Ok(Lock { store: self, unit, id, stored, writing: None });
            }
        }
    }

    pub async fn unlock(&self, unit: Scope) -> Result<Option<Holder>, StateFailure> {
        let Some(mut found) = self.current(&unit).await? else { return Ok(None) };
        let Some(claim) = found.record.claim.clone() else { return Ok(None) };
        while self.put(&unit, Some(&found.tag), Unit { version: Uuid::new_v4(), claim: None, ..found.record }).await?.is_none() {
            found = self.current(&unit).await?.filter(|next| next.record.claim.as_ref() == Some(&claim)).ok_or_else(|| self.changed(&unit))?;
        }
        Ok(Some(claim.holder))
    }

    async fn confirm(&self, unit: &Scope, tag: &str) -> Result<(), StateFailure> {
        self.head(&object(&self.backend, unit)).await?.filter(|found| found.e_tag() == Some(tag)).map(drop).ok_or_else(|| self.changed(unit))
    }

    // --- [RECORDS]

    pub(crate) async fn read(&self, unit: &Scope, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.opened(unit, &self.get(unit).await?.1, root) }

    pub(crate) async fn revision(&self, unit: &Scope, revision: Revision, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        let (_, record) = self.get(unit).await?;
        let key = revision.object(&self.backend, unit);
        match record.archive {
            Some(archive) if archive.revision == revision => root.open(&key, &archive.sealed).map(Some),
            _ if record.history.contains(&revision) => root.open(&key, &self.snapshot(&key, revision).await?.body).map(Some),
            _ => Ok(None),
        }
    }

    pub(crate) async fn inspect(&self, unit: &Scope, root: &StateKey) -> Result<(Option<Vec<u8>>, Vec<Revision>, Option<Holder>), StateFailure> {
        let (_, record) = self.get(unit).await?;
        let state = self.opened(unit, &record, root)?;
        let revisions = record.archive.iter().map(|archive| archive.revision).chain(record.history.into_iter().rev()).collect();
        Ok((state, revisions, record.claim.map(|held| held.holder)))
    }

    fn opened(&self, unit: &Scope, record: &Unit, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        record.state.as_deref().map(|sealed| root.open(&object(&self.backend, unit), sealed)).transpose()
    }

    async fn snapshot(&self, key: &str, revision: Revision) -> Result<Object, StateFailure> { self.fetch(key).await?.ok_or_else(|| StateFailure::MissingRevision { at: self.at(key), revision }) }

    async fn archive(&self, unit: &Scope, revision: Revision, sealed: &[u8], claim: &str) -> Result<(), StateFailure> {
        let key = revision.object(&self.backend, unit);
        let mut tag = None;
        while self.write(&key, sealed, tag.as_deref()).await?.is_none() {
            tag = self.fetch(&key).await?.map(|staged| staged.tag);
            self.confirm(unit, claim).await?;
        }
        Ok(())
    }

    // --- [CALLS]

    async fn put(&self, unit: &Scope, tag: Option<&str>, record: Unit) -> Result<Option<Stored>, StateFailure> {
        let written = self.write(&object(&self.backend, unit), &serde_json::to_vec(&record)?, tag).await?;
        Ok(written.map(|current| Stored { tag: current, record }))
    }

    async fn write(&self, key: &str, body: &[u8], tag: Option<&str>) -> Result<Option<String>, StateFailure> {
        let sent = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .set_if_match(tag.map(str::to_owned))
            .set_if_none_match(tag.is_none().then(|| "*".to_owned()))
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
                    || tag.is_some() && status(&failure) == Some(StatusCode::NOT_FOUND) && matches!(failure.as_service_error().and_then(ProvideErrorMetadata::code), Some("NoSuchKey" | "NotFound"));
                let failed = self.failure(Method::PUT, key, failure);
                if !raced && !failed.write_uncertain() {
                    return Err(failed);
                }
                failed
            }
        };
        match self.fetch(key).await {
            Ok(Some(found)) if found.body == body => Ok(Some(found.tag)),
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
                Ok(Some(Object { tag, body: body.to_vec() }))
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
        let Some(Object { tag, body }) = self.fetch(&object(&self.backend, unit)).await? else { return Ok(None) };
        read(&body).map(|record| Some(Stored { tag, record })).map_err(|source| StateFailure::Unread { at: self.location(unit), source })
    }

    async fn vacant(&self, unit: &Scope) -> Result<(), StateFailure> {
        let key = object(&self.backend, unit);
        let occupied = self.keys(&format!("{}/{unit}/", self.backend)).await?.into_iter().find(|found| *found != key);
        occupied.map_or(Ok(()), |object| Err(StateFailure::Occupied { bucket: self.bucket.clone(), object }))
    }

    // --- [EVIDENCE]

    fn tag(&self, key: &str, tag: Option<String>) -> Result<String, StateFailure> {
        tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| StateFailure::Untagged { bucket: self.bucket.clone(), object: key.to_owned() })
    }

    fn changed(&self, unit: &Scope) -> StateFailure { StateFailure::Changed { backend: self.backend.clone(), unit: unit.clone() } }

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

    pub(crate) fn state(&self, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.store.opened(&self.unit, &self.stored.record, root) }

    fn holds(&self, stored: &Stored) -> bool { stored.record.claim.as_ref().is_some_and(|held| held.id == self.id) }

    pub(crate) async fn current(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.holds(&self.stored).ok_or_else(|| self.store.changed(&self.unit))?;
        self.store.confirm(&self.unit, &self.stored.tag).await
    }

    pub(crate) async fn save(&mut self, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateFailure> {
        self.resume().await?;
        let (record, sealed) = (self.stored.record.clone(), root.seal(bytes)?);
        let archive = revision.map(|revision| Archived { revision, sealed: Arc::clone(&sealed) });
        self.commit(Unit { state: Some(sealed), archive, ..record }).await?;
        self.resume().await
    }

    pub(crate) async fn rekey(&mut self, root: &StateKey) -> Result<(), StateFailure> {
        self.resume().await?;
        let record = self.stored.record.clone();
        for &revision in &record.history {
            let key = revision.object(&self.store.backend, &self.unit);
            let found = self.store.snapshot(&key, revision).await?;
            if let Some(sealed) = root.reseal(&key, &found.body)? {
                self.current().await?;
                self.store.write(&key, &sealed, Some(&found.tag)).await?.ok_or_else(|| self.store.changed(&self.unit))?;
            }
        }
        match record.state.as_deref().map(|sealed| root.reseal(&object(&self.store.backend, &self.unit), sealed)).transpose()?.flatten() {
            Some(state) => self.commit(Unit { state: Some(state), ..record }).await,
            None => self.current().await,
        }
    }

    pub(crate) async fn release(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        while self.stored.record.claim.is_some() {
            match self.commit(Unit { claim: None, ..self.stored.record.clone() }).await {
                Err(StateFailure::Changed { .. }) => self.stored = self.store.current(&self.unit).await?.filter(|found| self.holds(found)).ok_or_else(|| self.store.changed(&self.unit))?,
                outcome => outcome?,
            }
        }
        Ok(())
    }

    pub(crate) async fn resume(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.holds(&self.stored).ok_or_else(|| self.store.changed(&self.unit))?;
        if let Some(Archived { revision, sealed }) = self.stored.record.archive.clone() {
            self.store.archive(&self.unit, revision, &sealed, &self.stored.tag).await?;
            self.stored.record.archive = None;
            self.stored.record.history.push(revision);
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
        (current.record.version == version || self.holds(&current)).ok_or_else(|| self.store.changed(&self.unit))?;
        self.stored = current;
        self.writing = None;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn object(backend: &Name, unit: &Scope) -> String { format!("{backend}/{unit}/state") }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }
