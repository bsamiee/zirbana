use std::collections::BTreeSet;
use std::sync::Arc;

use http::Method;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use nonempty_collections::nev;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::wire::read;

use super::{Link, StateKey, Store, Unit, object};
use crate::environment::Snapshot;
use crate::error::{StateFailure, decoded, released};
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

#[derive(Serialize, Deserialize)]
struct Claim {
    #[serde(flatten)]
    holder: Holder,
    importing: Option<Uuid>,
}

impl Store {
    pub async fn import_legacy(&self, unit: &Scope, root: &StateKey, holder: &Holder) -> Result<ImportStatus, StateFailure> {
        let importing = Uuid::new_v4();
        let (lock, body) = (self.legacy_lock(unit), serde_json::to_vec(&Claim { holder: holder.clone(), importing: Some(importing) })?);
        let mut interrupted = None;
        loop {
            match self.current(unit).await? {
                Some(found) if found.record.imported => return Ok(ImportStatus::PreviouslyImported),
                Some(_) => return Err(self.occupied(object(&self.backend, unit))),
                None => (),
            }
            let Some(tag) = self.write(&lock, &body, interrupted.as_deref(), None).await? else {
                interrupted = match self.legacy_claim(unit).await? {
                    Some((_, held)) if held.importing.is_none() => return Err(self.held(unit, held.holder)),
                    claim => claim.map(|(tag, _)| tag),
                };
                continue;
            };
            let outcome = match self.copy_legacy(unit, root, importing, (&lock, &tag)).await {
                Ok(Some(record)) => match self.put(unit, None, record).await {
                    Ok(Some(_)) => return Ok(ImportStatus::Imported),
                    Ok(None) => match self.current(unit).await {
                        Ok(Some(found)) if found.record.imported => return Ok(ImportStatus::PreviouslyImported),
                        Ok(Some(_)) => Err(self.occupied(object(&self.backend, unit))),
                        Ok(None) => {
                            interrupted = Some(tag);
                            continue;
                        }
                        Err(source) => Err(source),
                    },
                    Err(source) if source.write_uncertain() => return Err(StateFailure::ImportUnconfirmed { at: self.location(unit), source: Box::new(source) }),
                    Err(refused) => Err(refused),
                },
                Ok(None) => Ok(ImportStatus::Absent),
                Err(lost @ StateFailure::Changed { .. }) => return Err(lost),
                Err(source) => Err(source),
            };
            return released(outcome, self.release_legacy(unit, &tag).await, StateFailure::unreleased);
        }
    }

    async fn copy_legacy(&self, unit: &Scope, root: &StateKey, importing: Uuid, claim: (&str, &str)) -> Result<Option<Unit>, StateFailure> {
        let prefix = self.unit_prefix(unit);
        let [state_key, credentials_key] = ["state", "credentials"].map(|name| format!("{prefix}{name}.age"));
        let state = self.legacy_object(&state_key, root).await?;
        let credentials = self.legacy_object(&credentials_key, root).await?;
        let history = self.legacy_revisions(unit).await?;
        let expected = history
            .iter()
            .map(|(revision, _)| revision.object(&self.backend, unit))
            .chain([state_key.clone(), credentials_key, claim.0.to_owned(), object(&self.backend, unit)])
            .collect::<BTreeSet<_>>();
        self.keys(&prefix).await?.into_iter().find(|key| !expected.contains(key)).map_or(Ok(()), |found| Err(self.occupied(found)))?;
        match unit {
            _ if state.is_none() && credentials.is_none() && history.is_empty() => return Ok(None),
            Scope::Environment(_) => {
                let current = state.as_ref().map(|(_, bytes)| bytes.expose_secret());
                decoded::<Snapshot>(|| self.at(&state_key), current)?.ok_or_else(|| StateFailure::LegacyStateMissing { at: self.at(&state_key) })?;
            }
            Scope::Account | Scope::Machine(_) | Scope::App(_) => (),
        }
        let mut index = Vec::with_capacity(history.len());
        for (revision, source) in history {
            let (sealed, _) = self.legacy_object(&source, root).await?.ok_or_else(|| self.broken(&source))?;
            self.archive(unit, Link { revision, previous: index.last().copied() }, &sealed, claim).await?;
            index.push(revision);
        }
        self.fetch(claim.0).await?.filter(|found| found.tag == claim.1).ok_or_else(|| self.changed(unit))?;
        let [state, credentials] = [state, credentials].map(|held| held.map(|(sealed, _)| sealed));
        Ok(Some(Unit { version: importing, state, credentials, history: index.last().copied(), index, imported: true, ..Unit::default() }))
    }

    async fn legacy_revisions(&self, unit: &Scope) -> Result<Vec<(Revision, String)>, StateFailure> {
        let prefix = self.legacy_history_prefix(unit);
        let mut revisions = self
            .keys(&prefix)
            .await?
            .into_iter()
            .map(|key| {
                let text = key.strip_prefix(&prefix).and_then(|name| name.strip_suffix(".age")).ok_or_else(|| self.occupied(key.clone()))?;
                let at = DateTime::strptime("%Y%m%dT%H%M%SZ", text).and_then(|date| Offset::UTC.to_timestamp(date)).map_err(|source| StateFailure::LegacyHistory { object: key.clone(), source })?;
                let seconds = u128::from(at.as_second().abs_diff(Timestamp::MIN.as_second()));
                Ok((Revision { at, id: Uuid::new_v8(seconds.to_be_bytes()) }, key))
            })
            .collect::<Result<Vec<_>, StateFailure>>()?;
        revisions.sort_unstable();
        revisions
            .array_windows()
            .find(|[(first, _), (second, _)]| first.id == second.id)
            .map_or(Ok(()), |[_, (_, duplicate)]| Err(self.occupied(duplicate.clone())))?;
        Ok(revisions)
    }

    async fn legacy_object(&self, key: &str, root: &StateKey) -> Result<Option<(Arc<[u8]>, SecretSlice<u8>)>, StateFailure> {
        let Some(found) = self.fetch(key).await? else { return Ok(None) };
        let bytes = SecretSlice::from(root.open(key, &found.body)?);
        Ok(Some((found.body.into(), bytes)))
    }
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

impl Store {
    pub(super) fn unit_prefix(&self, unit: &Scope) -> String { format!("{}/{unit}/", self.backend) }

    pub(super) fn legacy_history_prefix(&self, unit: &Scope) -> String { format!("{}/history/{unit}/", self.backend) }

    fn legacy_lock(&self, unit: &Scope) -> String { format!("{}lock", self.unit_prefix(unit)) }

    async fn legacy_claim(&self, unit: &Scope) -> Result<Option<(String, Claim)>, StateFailure> {
        let key = self.legacy_lock(unit);
        let Some(found) = self.fetch(&key).await? else { return Ok(None) };
        read(&found.body).map(|claim| Some((found.tag, claim))).map_err(|source| StateFailure::Unread { at: self.at(&key), source })
    }

    pub(super) async fn unlock_legacy(&self, unit: &Scope) -> Result<Option<Holder>, StateFailure> {
        match self.legacy_claim(unit).await? {
            Some((tag, claim)) => self.release_legacy(unit, &tag).await.map(|()| Some(claim.holder)),
            None => Ok(None),
        }
    }

    async fn release_legacy(&self, unit: &Scope, tag: &str) -> Result<(), StateFailure> {
        let key = self.legacy_lock(unit);
        match self.client.delete_object().bucket(&self.bucket).key(&key).if_match(tag).send().await {
            Ok(_) => Ok(()),
            Err(failure) => match self.fetch(&key).await {
                Ok(None) => Ok(()),
                Ok(Some(found)) if found.tag != tag => Err(self.changed(unit)),
                Ok(Some(_)) => Err(self.failure(Method::DELETE, &key, failure)),
                Err(unread) => Err(StateFailure::Independent(nev![self.failure(Method::DELETE, &key, failure), unread])),
            },
        }
    }
}
