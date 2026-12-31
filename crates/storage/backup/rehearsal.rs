use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::time::Instant;

use crate::archives::{Archive, Subject};
use crate::errors::RepositoryError;
use crate::keys::Entry;
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Rehearsal<Checked> {
    pub subject: Subject,
    pub name: String,
    #[schemars(with = "String")]
    pub instant: Timestamp,
    #[schemars(with = "String")]
    pub took: SignedDuration,
    pub checked: Checked,
}

impl<Checked> Rehearsal<Checked> {
    pub async fn timed<E>(subject: Subject, name: String, instant: Timestamp, restoring: impl Future<Output = Result<Checked, E>>) -> Result<Self, E> {
        let began = Instant::now();
        let checked = restoring.await?;
        Ok(Self { subject, name, instant, took: elapsed(began), checked })
    }
}

#[derive(Debug)]
#[must_use = "`Repository::record_rehearsal` keeps the archive for it"]
pub struct Proof(Archive);

#[derive(Debug)]
pub struct Download {
    pub file: NamedTempFile,
    pub(crate) archive: Archive,
    pub(crate) took: SignedDuration,
}

impl Download {
    pub async fn rehearse<Checked, E, Restoring>(self, restore: impl FnOnce(NamedTempFile) -> Restoring) -> Result<(Rehearsal<Checked>, Proof), E>
    where Restoring: Future<Output = Result<Checked, E>> {
        let Self { file, archive, took } = self;
        let rehearsal = Rehearsal::timed(archive.subject.clone(), archive.id.to_string(), archive.captured, restore(file)).await?;
        Ok((Rehearsal { took: took.saturating_add(rehearsal.took), ..rehearsal }, Proof(archive)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    pub async fn record_rehearsal(&self, Proof(archive): Proof) -> Result<(), RepositoryError> { self.record(&archive, &Entry::rehearsal(&archive)).await }
}

pub(crate) fn elapsed(began: Instant) -> SignedDuration { SignedDuration::from_millis(i64::try_from(began.elapsed().as_millis()).unwrap_or(i64::MAX)) }
