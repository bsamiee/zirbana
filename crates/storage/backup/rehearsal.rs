use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::time::Instant;

use crate::archives::{Archive, ArchiveId, Subject};
use crate::journal::Entry;
use crate::repository::{Repository, RepositoryError};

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

#[derive(Debug)]
pub struct Fetched {
    archive: Archive,
    file: NamedTempFile,
    took: SignedDuration,
}

#[derive(Debug)]
#[must_use = "`Repository::record_rehearsal` keeps the archive for it"]
pub struct Proof {
    archive: Archive,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Checked> Rehearsal<Checked> {
    pub async fn timed<E>(subject: Subject, name: String, instant: Timestamp, restoring: impl Future<Output = Result<Checked, E>>) -> Result<Self, E> {
        let (checked, took) = timed(restoring).await?;
        Ok(Self { subject, name, instant, took, checked })
    }
}

impl Fetched {
    pub async fn rehearse<Checked, E, Restoring>(self, restore: impl FnOnce(NamedTempFile) -> Restoring) -> Result<(Rehearsal<Checked>, Proof), E>
    where Restoring: Future<Output = Result<Checked, E>> {
        let Self { archive, file, took } = self;
        let rehearsal = Rehearsal::timed(archive.subject.clone(), ArchiveId::from(&archive).to_string(), archive.captured, restore(file)).await?;
        Ok((Rehearsal { took: took.saturating_add(rehearsal.took), ..rehearsal }, Proof { archive }))
    }
}

impl Repository {
    pub async fn fetch(&self, archive: &Archive, file: NamedTempFile) -> Result<Fetched, RepositoryError> {
        let (file, took) = timed(self.download(archive, file)).await?;
        Ok(Fetched { archive: archive.clone(), file, took })
    }

    pub async fn record_rehearsal(&self, Proof { archive }: Proof) -> Result<(), RepositoryError> {
        self.refresh(&archive).await?;
        self.announce(&archive.subject, &Entry::rehearsal(&archive)).await?.require_present(&ArchiveId::from(&archive))
    }
}

async fn timed<T, E>(work: impl Future<Output = Result<T, E>>) -> Result<(T, SignedDuration), E> {
    let began = Instant::now();
    let done = work.await?;
    Ok((done, SignedDuration::from_millis(i64::try_from(began.elapsed().as_millis()).unwrap_or(i64::MAX))))
}
