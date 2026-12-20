use std::collections::BTreeSet;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::Method;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use serde::Serialize;
use uuid::Uuid;
use zirbana_document::wire::read;

use super::{Holder, Link, ObjectKind, ReadObject, Revision, StateKey, Store, Unit, object};
use crate::address::StateUnit;
use crate::environment::EnvironmentState;
use crate::error::{StateError, StateLocation, decoded};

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
struct Claim<'a> {
    #[serde(flatten)]
    holder: &'a Holder,
    importing: Uuid,
}

impl Store {
    pub async fn import_legacy(&self, unit: &StateUnit, root: &StateKey, holder: &Holder) -> Result<ImportStatus, StateError> {
        match self.current(unit).await? {
            Some(held) if held.record.imported => Ok(ImportStatus::PreviouslyImported),
            Some(_) => Err(self.occupied(object(&self.backend, unit))),
            None => self.claim_legacy(unit, root, holder).await,
        }
    }

    async fn claim_legacy(&self, unit: &StateUnit, root: &StateKey, holder: &Holder) -> Result<ImportStatus, StateError> {
        let lock = self.legacy_lock(unit);
        let claim = Claim { holder, importing: Uuid::new_v4() };
        let body = serde_json::to_vec(&claim).map_err(io::Error::from)?;
        let tag = match self.write(&lock, &body, None, None).await? {
            Some(tag) => Ok(tag),
            None => match self.read_object(&lock).await? {
                Some(found) => Err(self.held(unit.clone(), self.legacy_holder(&lock, &found)?)),
                None => Err(self.changed(unit.clone())),
            },
        }?;
        let result = self.transfer_legacy(unit, root, &lock, &tag, claim.importing).await;
        let result = match result {
            Ok(ImportStatus::Imported | ImportStatus::PreviouslyImported) => return result,
            Err(source) => match self.current(unit).await {
                Ok(Some(current)) if current.record.version == claim.importing => return Ok(ImportStatus::Imported),
                Ok(Some(current)) if current.record.imported => return Ok(ImportStatus::PreviouslyImported),
                Err(release) => return Err(StateError::Unreleased { source: Box::new(source), release: Box::new(release) }),
                Ok(_) => Err(source),
            },
            Ok(ImportStatus::Absent) => Ok(ImportStatus::Absent),
        };
        match (result, self.release_legacy(unit, &lock, &tag).await) {
            (result, Ok(())) => result,
            (Err(source), Err(release)) => Err(StateError::Unreleased { source: Box::new(source), release: Box::new(release) }),
            (Ok(_), Err(source)) => Err(source),
        }
    }

    async fn transfer_legacy(&self, unit: &StateUnit, root: &StateKey, lock: &str, tag: &str, importing: Uuid) -> Result<ImportStatus, StateError> {
        match self.current(unit).await? {
            Some(held) if held.record.imported => return Ok(ImportStatus::PreviouslyImported),
            Some(_) => return Err(self.occupied(object(&self.backend, unit))),
            None => (),
        }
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
            None if state.is_none() && credentials.is_none() && history.is_empty() => return Ok(ImportStatus::Absent),
            None => (),
        }
        (!matches!(unit, StateUnit::Environment(_)) || state.is_some())
            .ok_or_else(|| StateError::LegacyStateMissing { at: StateLocation::Object { bucket: self.bucket.clone(), object: state_key } })?;
        let mut previous = None;
        for (revision, old_key) in history {
            let key = revision.object(&self.backend, unit);
            let ciphertext = self.legacy_ciphertext(unit, ObjectKind::History(revision), &old_key, root).await?.ok_or_else(|| self.broken_history(old_key))?;
            let metadata = serde_json::to_string(&Link { revision, previous }).map_err(io::Error::from)?;
            self.write(&key, &ciphertext, None, Some(&metadata)).await?.ok_or(StateError::Recorded { revision })?;
            previous = Some(revision);
        }
        let record = Unit {
            version: importing,
            state: state.map(|sealed| BASE64_STANDARD.encode(sealed)),
            credentials: credentials.map(|sealed| BASE64_STANDARD.encode(sealed)),
            history: previous,
            imported: true,
            ..Unit::default()
        };
        let current = self.read_object(lock).await?;
        current.is_some_and(|held| held.tag.as_deref() == Some(tag)).ok_or_else(|| self.changed(unit.clone()))?;
        self.put(unit, &record, None).await?.ok_or_else(|| self.changed(unit.clone()))?;
        Ok(ImportStatus::Imported)
    }

    async fn legacy_revisions(&self, unit: &StateUnit) -> Result<Vec<(Revision, String)>, StateError> {
        let prefix = self.legacy_history_prefix(unit);
        let mut revisions = self
            .list(&prefix)
            .await?
            .into_iter()
            .map(|object| {
                let text = object.strip_prefix(&prefix).and_then(|path| path.strip_suffix(".age")).ok_or_else(|| self.occupied(object.clone()))?;
                let at = DateTime::strptime("%Y%m%dT%H%M%SZ", text).and_then(|date| Offset::UTC.to_timestamp(date)).map_err(|source| StateError::LegacyHistory { object: object.clone(), source })?;
                let seconds = u128::from(at.as_second().abs_diff(Timestamp::MIN.as_second()));
                Ok::<_, StateError>((Revision { at, id: Uuid::new_v8(seconds.to_be_bytes()) }, object))
            })
            .collect::<Result<Vec<_>, _>>()?;
        revisions.sort_unstable_by_key(|(revision, _)| revision.at);
        Ok(revisions)
    }

    async fn legacy_ciphertext(&self, unit: &StateUnit, kind: ObjectKind, object: &str, root: &StateKey) -> Result<Option<Vec<u8>>, StateError> {
        self.read_object(object)
            .await?
            .map(|held| {
                let bytes = root.open(&held.body).map_err(|source| StateError::Sealed { object: object.to_owned(), source })?;
                match (unit, kind) {
                    (StateUnit::Environment(_), ObjectKind::State) => {
                        let at = || StateLocation::Object { bucket: self.bucket.clone(), object: object.to_owned() };
                        decoded::<EnvironmentState>(at, Some(&bytes))?;
                    }
                    _ => (),
                }
                Ok(held.body)
            })
            .transpose()
    }
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

impl Store {
    pub(super) fn unit_prefix(&self, unit: &StateUnit) -> String { format!("{}/{unit}/", self.backend) }

    pub(super) fn legacy_history_prefix(&self, unit: &StateUnit) -> String { format!("{}/history/{unit}/", self.backend) }

    fn legacy_lock(&self, unit: &StateUnit) -> String { format!("{}lock", self.unit_prefix(unit)) }

    fn legacy_holder(&self, object: &str, lock: &ReadObject) -> Result<Holder, StateError> {
        read(&lock.body).map_err(|source| StateError::Unread { at: StateLocation::Object { bucket: self.bucket.clone(), object: object.to_owned() }, source })
    }

    pub(super) async fn unlock_legacy(&self, unit: &StateUnit) -> Result<Option<Holder>, StateError> {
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

    async fn release_legacy(&self, unit: &StateUnit, object: &str, tag: &str) -> Result<(), StateError> {
        match self.client.delete_object().bucket(&self.bucket).key(object).if_match(tag).send().await {
            Ok(_) => Ok(()),
            Err(source) => match self.read_object(object).await {
                Ok(None) => Ok(()),
                Ok(Some(current)) if current.tag.as_deref() != Some(tag) => Err(self.changed(unit.clone())),
                _ => Err(self.failure(Method::DELETE, object, source)),
            },
        }
    }
}
