//! The deadline file of an expiring container where `tend` runs, written by rename (decision 226), and its renewal by the bytes the container
//! received (decision 228).

use std::io::{self, Write as _};
use std::path::Path;

use bollard::models::ContainerSummary;
use bollard::query_parameters::StatsOptions;
use futures::TryStreamExt as _;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use zirbana_planner::deadline::{Record, renewal};

use super::{Docker, DriverError};

/// The record a deadline file holds, none where no file is, its failure naming its field, and a list or text after the record refused.
pub(crate) async fn held(file: &Path) -> Result<Option<Record>, DriverError> {
    let failed = |source| DriverError::Record { file: file.to_owned(), source };
    let bytes = match fs_err::tokio::read(file).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(None),
        bytes => bytes.map_err(failed)?,
    };
    zirbana_document::read(&bytes).map(Some).map_err(|source| failed(io::Error::new(io::ErrorKind::InvalidData, source)))
}

/// Renews an expiring container's deadline by the bytes it received since the last sweep, returning the record it wrote, or none.
///
/// It reads the container's deadline `file`, an absent one being none, takes one `stats` of it, and writes the record `renewal` gives in place of
/// that file by rename. `deadline` is the container's `zirbana.deadline` label, which a first sweep records.
pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, deadline: Timestamp, now: Timestamp) -> Result<Option<Record>, DriverError> {
    let failed = |source| DriverError::Record { file: file.to_owned(), source };
    // Docker lists every container with its id and answers a one-shot `stats` with one record.
    let unanswered = || DriverError::Unanswered { subject: container.names.as_deref().unwrap_or_default().join(", ") };
    let id = container.id.as_deref().ok_or_else(unanswered)?;
    let stats = docker.stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await?.ok_or_else(unanswered)?;
    let record = renewal(held(file).await?.as_ref(), deadline, container, &stats, now)?;
    if let Some(written) = &record {
        let (file, bytes) = (file.to_owned(), serde_json::to_vec(written).map_err(|source| failed(source.into()))?);
        let renamed = tokio::task::spawn_blocking(move || {
            let folder = file.parent().unwrap_or_else(|| Path::new(""));
            fs_err::create_dir_all(folder)?;
            let mut staged = NamedTempFile::new_in(folder)?;
            staged.write_all(&bytes)?;
            staged.persist(&file).map(drop).map_err(io::Error::from)
        });
        renamed.await.map_err(io::Error::from).flatten().map_err(failed)?;
    }
    Ok(record)
}
