use core::error::Error;
use std::io;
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
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::reference::Kind;

use crate::encryption::StateKey;
use crate::environment::Holder;
use crate::errors::{StateFailure, StateLocation};
use crate::journal::Revision;

// --- [TYPES] ---------------------------------------------------------------------------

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
struct Envelope {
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
    record: Envelope,
}

struct Object {
    tag: String,
    body: Vec<u8>,
}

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
    environment: Name,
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

    pub(crate) async fn lock(&self, environment: Name, holder: &Holder) -> Result<Lock<'_>, StateFailure> {
        let id = Uuid::new_v4();
        loop {
            let (tag, record) = self.get(&environment).await?;
            let claimed = match record.claim {
                Some(held) => return Err(StateFailure::Held { backend: self.backend.clone(), environment, holder: Box::new(held.holder) }),
                None => Envelope { version: Uuid::new_v4(), claim: Some(Holding { id, holder: holder.clone() }), ..record },
            };
            if let Some(stored) = self.put(&environment, tag.as_deref(), claimed).await? {
                return Ok(Lock { store: self, environment, id, stored, writing: None });
            }
        }
    }

    pub async fn unlock(&self, environment: Name) -> Result<Option<Holder>, StateFailure> {
        let (Some(tag), record) = self.get(&environment).await? else { return Ok(None) };
        let Some(claim) = record.claim.clone() else { return Ok(None) };
        let mut found = Stored { tag, record };
        while self.put(&environment, Some(&found.tag), Envelope { version: Uuid::new_v4(), claim: None, ..found.record }).await?.is_none() {
            found = self.current(&environment).await?.filter(|next| next.record.claim.as_ref() == Some(&claim)).ok_or_else(|| self.changed(&environment))?;
        }
        Ok(Some(claim.holder))
    }

    async fn confirm(&self, environment: &Name, tag: &str) -> Result<(), StateFailure> {
        self.head(&object(&self.backend, environment)).await?.filter(|found| found.e_tag() == Some(tag)).map(drop).ok_or_else(|| self.changed(environment))
    }

    // --- [RECORDS]

    pub(crate) async fn read(&self, environment: &Name, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.state(environment, &self.get(environment).await?.1, root) }

    pub(crate) async fn revision(&self, environment: &Name, revision: Revision, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        let (_, record) = self.get(environment).await?;
        let key = archived(&self.backend, environment, revision);
        match record.archive {
            Some(archive) if archive.revision == revision => self.opened(&key, &archive.sealed, root).map(Some),
            _ if record.history.contains(&revision) => self.opened(&key, &self.snapshot(&key, revision).await?.body, root).map(Some),
            _ => Ok(None),
        }
    }

    pub(crate) async fn inspect(&self, environment: &Name, root: &StateKey) -> Result<(Option<Vec<u8>>, Vec<Revision>, Option<Holder>), StateFailure> {
        let (_, record) = self.get(environment).await?;
        let state = self.state(environment, &record, root)?;
        let revisions = record.archive.iter().map(|archive| archive.revision).chain(record.history.into_iter().rev()).collect();
        Ok((state, revisions, record.claim.map(|held| held.holder)))
    }

    fn state(&self, environment: &Name, record: &Envelope, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        record.state.as_deref().map(|sealed| self.opened(&object(&self.backend, environment), sealed, root)).transpose()
    }

    fn opened(&self, key: &str, sealed: &[u8], root: &StateKey) -> Result<Vec<u8>, StateFailure> { root.open(sealed).map_err(|source| self.unread(key, source)) }

    fn resealed(&self, key: &str, sealed: &[u8], root: &StateKey) -> Result<Option<Arc<[u8]>>, StateFailure> { root.reseal(sealed).map_err(|source| self.unread(key, source)) }

    async fn snapshot(&self, key: &str, revision: Revision) -> Result<Object, StateFailure> { self.fetch(key).await?.ok_or_else(|| self.unread(key, format!("revision {revision} is missing"))) }

    async fn archive(&self, environment: &Name, revision: Revision, sealed: &[u8]) -> Result<(), StateFailure> {
        let key = archived(&self.backend, environment, revision);
        self.write(&key, sealed, None).await?.map(drop).ok_or_else(|| self.unread(&key, format!("another snapshot is stored as revision {revision}")))
    }

    // --- [CALLS]

    async fn put(&self, environment: &Name, tag: Option<&str>, record: Envelope) -> Result<Option<Stored>, StateFailure> {
        let written = self.write(&object(&self.backend, environment), &serde_json::to_vec(&record).map_err(io::Error::from)?, tag).await?;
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
            Ok(written) => match self.tag(written.e_tag) {
                Ok(written) => return Ok(Some(written)),
                Err(untagged) => untagged,
            },
            Err(failure) if status(&failure) == Some(StatusCode::NOT_IMPLEMENTED) => return Err(self.unconditional()),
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
            Err(unread) => Err(failed.beside(unread)),
        }
    }

    async fn fetch(&self, key: &str) -> Result<Option<Object>, StateFailure> {
        match self.client.get_object().bucket(&self.bucket).key(key).send().await {
            Ok(answer) => {
                let tag = self.tag(answer.e_tag)?;
                let body = answer.body.collect().await.map_err(io::Error::from)?;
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

    async fn get(&self, environment: &Name) -> Result<(Option<String>, Envelope), StateFailure> {
        match self.current(environment).await? {
            Some(Stored { tag, record }) => Ok((Some(tag), record)),
            None => self.vacant(environment).await,
        }
    }

    async fn current(&self, environment: &Name) -> Result<Option<Stored>, StateFailure> {
        let key = object(&self.backend, environment);
        let Some(Object { tag, body }) = self.fetch(&key).await? else { return Ok(None) };
        read(&body).map(|record| Some(Stored { tag, record })).map_err(|source| self.unread(&key, source))
    }

    async fn vacant(&self, environment: &Name) -> Result<(Option<String>, Envelope), StateFailure> {
        let prefix = history(&self.backend, environment);
        let listed = self.client.list_objects_v2().bucket(&self.bucket).prefix(&prefix).max_keys(1).send().await.map_err(|failure| self.failure(Method::GET, &prefix, failure))?;
        match listed.contents().first().and_then(|entry| entry.key()) {
            None => Ok(Default::default()),
            Some(found) => self
                .current(environment)
                .await?
                .map(|Stored { tag, record }| (Some(tag), record))
                .ok_or_else(|| self.unread(&object(&self.backend, environment), format!("`{found}` exists without its environment state"))),
        }
    }

    // --- [EVIDENCE]

    fn tag(&self, tag: Option<String>) -> Result<String, StateFailure> { tag.filter(|tag| !tag.is_empty() && tag != "*").ok_or_else(|| self.unconditional()) }

    fn unconditional(&self) -> StateFailure { StateFailure::Unconditional { bucket: self.bucket.clone() } }

    fn unread(&self, key: &str, source: impl Into<Box<dyn Error + Send + Sync>>) -> StateFailure { StateFailure::Unread { at: self.at(key), source: source.into() } }

    fn changed(&self, environment: &Name) -> StateFailure { StateFailure::Changed { at: self.location(environment) } }

    fn at(&self, key: &str) -> StateLocation { StateLocation::Object { bucket: self.bucket.clone(), object: key.to_owned() } }

    pub(crate) fn location(&self, environment: &Name) -> StateLocation { self.at(&object(&self.backend, environment)) }

    pub(crate) fn history_location(&self, environment: &Name, revision: Revision) -> StateLocation { self.at(&archived(&self.backend, environment, revision)) }

    fn failure<E>(&self, method: Method, key: &str, error: SdkError<E, HttpResponse>) -> StateFailure
    where aws_sdk_s3::Error: From<E> {
        StateFailure::Request { method, at: self.at(key), status: status(&error), source: Box::new(error.map_service_error(aws_sdk_s3::Error::from)) }
    }
}

impl Lock<'_> {
    pub(crate) fn location(&self) -> StateLocation { self.store.location(&self.environment) }

    pub(crate) fn state(&self, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> { self.store.state(&self.environment, &self.stored.record, root) }

    fn holds(&self, stored: &Stored) -> bool { stored.record.claim.as_ref().is_some_and(|held| held.id == self.id) }

    pub(crate) async fn current(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.holds(&self.stored).ok_or_else(|| self.store.changed(&self.environment))?;
        self.store.confirm(&self.environment, &self.stored.tag).await
    }

    pub(crate) async fn save(&mut self, root: &StateKey, bytes: &[u8], revision: Option<Revision>) -> Result<(), StateFailure> {
        self.resume().await?;
        let record = self.stored.record.clone();
        revision.map(|revision| record.history.iter().all(|prior| prior.id != revision.id).ok_or_else(|| StateFailure::recorded(revision))).transpose()?;
        let sealed = root.seal(bytes)?;
        let archive = revision.map(|revision| Archived { revision, sealed: Arc::clone(&sealed) });
        self.commit(Envelope { state: Some(sealed), archive, ..record }).await?;
        self.resume().await
    }

    pub(crate) async fn rekey(&mut self, root: &StateKey) -> Result<(), StateFailure> {
        self.resume().await?;
        let record = self.stored.record.clone();
        for &revision in &record.history {
            let key = archived(&self.store.backend, &self.environment, revision);
            let found = self.store.snapshot(&key, revision).await?;
            if let Some(sealed) = self.store.resealed(&key, &found.body, root)? {
                self.current().await?;
                self.store.write(&key, &sealed, Some(&found.tag)).await?.ok_or_else(|| self.store.changed(&self.environment))?;
            }
        }
        match record.state.as_deref().map(|sealed| self.store.resealed(&object(&self.store.backend, &self.environment), sealed, root)).transpose()?.flatten() {
            Some(state) => self.commit(Envelope { state: Some(state), ..record }).await,
            None => self.current().await,
        }
    }

    pub(crate) async fn release(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        while self.stored.record.claim.is_some() {
            match self.commit(Envelope { claim: None, ..self.stored.record.clone() }).await {
                Err(StateFailure::Changed { .. }) =>
                    self.stored = self.store.current(&self.environment).await?.filter(|found| self.holds(found)).ok_or_else(|| self.store.changed(&self.environment))?,
                outcome => outcome?,
            }
        }
        Ok(())
    }

    pub(crate) async fn resume(&mut self) -> Result<(), StateFailure> {
        self.refresh().await?;
        self.holds(&self.stored).ok_or_else(|| self.store.changed(&self.environment))?;
        match &self.stored.record.archive {
            Some(Archived { revision, sealed }) => {
                self.store.archive(&self.environment, *revision, sealed).await?;
                let mut record = self.stored.record.clone();
                record.archive = None;
                record.history.push(*revision);
                self.commit(record).await
            }
            None => Ok(()),
        }
    }

    async fn commit(&mut self, record: Envelope) -> Result<(), StateFailure> {
        let version = Uuid::new_v4();
        self.writing = Some(version);
        let written = self.store.put(&self.environment, Some(&self.stored.tag), Envelope { version, ..record }).await;
        self.writing = written.as_ref().err().filter(|source| source.write_uncertain()).map(|_| version);
        self.stored = written?.ok_or_else(|| self.store.changed(&self.environment))?;
        Ok(())
    }

    pub(crate) async fn refresh(&mut self) -> Result<(), StateFailure> {
        let Some(version) = self.writing else { return Ok(()) };
        let current = self.store.current(&self.environment).await?.ok_or_else(|| self.store.changed(&self.environment))?;
        (current.record.version == version || self.holds(&current)).ok_or_else(|| self.store.changed(&self.environment))?;
        self.stored = current;
        self.writing = None;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn prefix(backend: &Name, environment: &Name) -> String { format!("{backend}/{}/{environment}/", Kind::Environment) }

fn object(backend: &Name, environment: &Name) -> String { format!("{}state", prefix(backend, environment)) }

fn history(backend: &Name, environment: &Name) -> String { format!("{}history/", prefix(backend, environment)) }

fn archived(backend: &Name, environment: &Name, revision: Revision) -> String { format!("{}{}.age", history(backend, environment), revision.id) }

fn status<E>(failure: &SdkError<E, HttpResponse>) -> Option<StatusCode> { failure.raw_response().map(|raw| raw.status().into()) }
