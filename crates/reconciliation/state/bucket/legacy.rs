use std::collections::BTreeSet;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use http::Method;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use secrecy::{ExposeSecret, SecretBox};
use serde::Serialize;
use uuid::Uuid;
use zirbana_document::wire::read;

use super::{Link, ObjectKind, ReadObject, StateKey, Store, Unit, object};
use crate::environment::Snapshot;
use crate::error::{StateFailure, StateLocation, decoded, released};
use crate::unit::{Holder, Revision, Scope};

// --- [IMPORT] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum ImportStatus {
    #[display("No legacy state is present.")]
    Absent,
    #[display("Imported legacy state and history.")]
    Imported,
    #[display("Legacy state was already imported.")]
    PreviouslyImported,
}

#[derive(Serialize)]
struct Claim<'holder> {
    #[serde(flatten)]
    holder: &'holder Holder,
    importing: Uuid,
}

impl Store {
    pub async fn import_legacy(&self, unit: &Scope, root: &StateKey, holder: &Holder) -> Result<ImportStatus, StateFailure> {
        match self.current(unit).await? {
            Some(held) if held.record.imported => Ok(ImportStatus::PreviouslyImported),
            Some(_) => Err(self.occupied(object(&self.backend, unit))),
            None => Box::pin(self.claim_legacy(unit, root, holder)).await,
        }
    }

    async fn claim_legacy(&self, unit: &Scope, root: &StateKey, holder: &Holder) -> Result<ImportStatus, StateFailure> {
        let lock = self.legacy_lock(unit);
        let claim = Claim { holder, importing: Uuid::new_v4() };
        let body = serde_json::to_vec(&claim)?;
        let tag = match self.write(&lock, &body, None, None).await? {
            Some(tag) => Ok(tag),
            None => match self.read_object(&lock).await? {
                Some(found) => Err(self.held(unit.clone(), self.legacy_holder(&lock, &found)?)),
                None => Err(self.changed(unit.clone())),
            },
        }?;
        let staged = Box::pin(self.copy_legacy(unit, root, &lock, &tag, claim.importing)).await;
        match staged {
            Ok(Some(record)) => match self.put(unit, &record, None).await {
                Ok(Some(_)) => Ok(ImportStatus::Imported),
                Err(source) if source.write_uncertain() => match self.current(unit).await {
                    Ok(Some(current)) if current.record.version == claim.importing => Ok(ImportStatus::Imported),
                    Ok(Some(current)) if current.record.imported => Ok(ImportStatus::PreviouslyImported),
                    observed => {
                        let source = match observed {
                            Err(observation) => StateFailure::Independent(nonempty_collections::nev![source, observation]),
                            Ok(_) => source,
                        };
                        Err(StateFailure::ImportUnconfirmed { at: self.location(unit), source: Box::new(source) })
                    }
                },
                result => {
                    let outcome = result.map_or_else(Err, |_| Err(self.changed(unit.clone())));
                    released(outcome, self.release_legacy(unit, &lock, &tag).await, StateFailure::unreleased)
                }
            },
            staged => released(staged.map(|_| ImportStatus::Absent), self.release_legacy(unit, &lock, &tag).await, StateFailure::unreleased),
        }
    }

    async fn copy_legacy(&self, unit: &Scope, root: &StateKey, lock: &str, tag: &str, importing: Uuid) -> Result<Option<Unit>, StateFailure> {
        let prefix = self.unit_prefix(unit);
        let state_key = format!("{prefix}state.age");
        let credentials_key = format!("{prefix}credentials.age");
        let history = self.legacy_revisions(unit);
        let (state, credentials, history) =
            tokio::join!(self.legacy_ciphertext(unit, ObjectKind::State, &state_key, root), self.legacy_ciphertext(unit, ObjectKind::Credentials, &credentials_key, root), history);
        let (state, credentials, history) = (state?, credentials?, history?);
        let expected = history.iter().map(|(revision, _)| revision.object(&self.backend, unit)).collect::<BTreeSet<_>>();
        match self.foreign(&prefix, |key| key != state_key && key != credentials_key && key != lock && !expected.contains(key)).await? {
            Some(found) => return Err(self.occupied(found)),
            None if state.is_none() && credentials.is_none() && history.is_empty() => return Ok(None),
            None => (),
        }
        (!matches!(unit, Scope::Environment(_)) || state.is_some()).ok_or_else(|| StateFailure::LegacyStateMissing { at: StateLocation::Object { bucket: self.bucket.clone(), object: state_key } })?;
        let mut index = Vec::with_capacity(history.len());
        for (revision, old_key) in history {
            let key = revision.object(&self.backend, unit);
            let ciphertext = self.legacy_ciphertext(unit, ObjectKind::History(revision), &old_key, root).await?.ok_or_else(|| self.broken_history(old_key))?;
            let metadata = serde_json::to_string(&Link { revision, previous: index.last().copied() })?;
            self.write(&key, &ciphertext, None, Some(&metadata)).await?.ok_or(StateFailure::Recorded { revision })?;
            index.push(revision);
        }
        let record = Unit { version: importing, state: state.map(Arc::from), credentials: credentials.map(Arc::from), history: index.last().copied(), index, imported: true, ..Unit::default() };
        let current = self.read_object(lock).await?;
        current.is_some_and(|held| held.tag.as_deref() == Some(tag)).ok_or_else(|| self.changed(unit.clone()))?;
        Ok(Some(record))
    }

    async fn legacy_revisions(&self, unit: &Scope) -> Result<Vec<(Revision, String)>, StateFailure> {
        let prefix = self.legacy_history_prefix(unit);
        let mut revisions = self
            .list(&prefix)
            .await?
            .into_iter()
            .map(|object| {
                let text = object.strip_prefix(&prefix).and_then(|path| path.strip_suffix(".age")).ok_or_else(|| self.occupied(object.clone()))?;
                let at = DateTime::strptime("%Y%m%dT%H%M%SZ", text).and_then(|date| Offset::UTC.to_timestamp(date)).map_err(|source| StateFailure::LegacyHistory { object: object.clone(), source })?;
                let seconds = u128::from(at.as_second().abs_diff(Timestamp::MIN.as_second()));
                Ok::<_, StateFailure>((Revision { at, id: Uuid::new_v8(seconds.to_be_bytes()) }, object))
            })
            .collect::<Result<Vec<_>, _>>()?;
        revisions.sort_unstable_by_key(|(revision, _)| revision.at);
        Ok(revisions)
    }

    async fn legacy_ciphertext(&self, unit: &Scope, kind: ObjectKind, object: &str, root: &StateKey) -> Result<Option<Vec<u8>>, StateFailure> {
        self.read_object(object)
            .await?
            .map(|held| {
                let plaintext = root.open(&held.body).map_err(|source| StateFailure::Sealed { object: object.to_owned(), source })?;
                let bytes = SecretBox::new(plaintext.into_boxed_slice());
                if let (Scope::Environment(_), ObjectKind::State) = (unit, kind) {
                    let at = || StateLocation::Object { bucket: self.bucket.clone(), object: object.to_owned() };
                    decoded::<Snapshot>(at, Some(bytes.expose_secret()))?;
                }
                Ok(held.body)
            })
            .transpose()
    }
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

impl Store {
    pub(super) fn unit_prefix(&self, unit: &Scope) -> String { format!("{}/{unit}/", self.backend) }

    pub(super) fn legacy_history_prefix(&self, unit: &Scope) -> String { format!("{}/history/{unit}/", self.backend) }

    fn legacy_lock(&self, unit: &Scope) -> String { format!("{}lock", self.unit_prefix(unit)) }

    fn legacy_holder(&self, object: &str, lock: &ReadObject) -> Result<Holder, StateFailure> {
        read(&lock.body).map_err(|source| StateFailure::Unread { at: StateLocation::Object { bucket: self.bucket.clone(), object: object.to_owned() }, source })
    }

    pub(super) async fn unlock_legacy(&self, unit: &Scope) -> Result<Option<Holder>, StateFailure> {
        let object = self.legacy_lock(unit);
        match self.read_object(&object).await? {
            Some(lock) => {
                let holder = self.legacy_holder(&object, &lock)?;
                self.release_legacy(unit, &object, &self.tag(&object, lock.tag)?).await?;
                Ok(Some(holder))
            }
            None => Ok(None),
        }
    }

    async fn release_legacy(&self, unit: &Scope, object: &str, tag: &str) -> Result<(), StateFailure> {
        match self.client.delete_object().bucket(&self.bucket).key(object).if_match(tag).customize().config_override(aws_sdk_s3::Config::builder().retry_config(RetryConfig::disabled())).send().await {
            Ok(_) => Ok(()),
            Err(source) => match self.read_object(object).await {
                Ok(None) => Ok(()),
                Ok(Some(current)) if current.tag.as_deref() != Some(tag) => Err(self.changed(unit.clone())),
                _ => Err(self.failure(Method::DELETE, object, source)),
            },
        }
    }
}
