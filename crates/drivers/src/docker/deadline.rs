//! The deadline file of an expiring container where `tend` runs, written by rename (decision 226), and its renewal by the bytes the container
//! received (decision 228).

use std::io::{self, Write as _};
use std::path::Path;

use bollard::models::ContainerSummary;
use bollard::query_parameters::StatsOptions;
use futures::TryStreamExt as _;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use zirbana_planner::supervisor::{Record, renewal};

use super::{Docker, DriverError};

/// Renews an expiring container's deadline by the bytes it received since the last sweep, returning the record it wrote, or none.
///
/// It reads the container's deadline `file`, an absent one being none, takes one `stats` of it, and writes the record `renewal` gives in place of
/// that file by rename. `deadline` is the container's `zirbana.deadline` label, which a first sweep records.
pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, deadline: Timestamp, now: Timestamp) -> Result<Option<Record>, DriverError> {
    let failed = |source| DriverError::Record { file: file.to_owned(), source };
    // Docker lists every container with its id and answers a one-shot `stats` with one record.
    let unanswered = || DriverError::Unanswered { subject: container.names.iter().flatten().map(String::as_str).collect::<Vec<_>>().join(", ") };
    let id = container.id.as_deref().ok_or_else(unanswered)?;
    let stats = docker.stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await?.ok_or_else(unanswered)?;
    // A record's failure names its field, and text after the record is refused.
    let decoded = |bytes: &[u8]| -> io::Result<Record> {
        let mut json = serde_json::Deserializer::from_slice(bytes);
        let record = serde_path_to_error::deserialize(&mut json).map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
        json.end()?;
        Ok(record)
    };
    let held = match fs_err::tokio::read(file).await {
        Ok(bytes) => Some(decoded(&bytes).map_err(failed)?),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => None,
        Err(source) => return Err(failed(source)),
    };
    let record = renewal(held.as_ref(), deadline, container, &stats, now)?;
    if let Some(written) = &record {
        let (file, bytes) = (file.to_owned(), serde_json::to_vec(written).map_err(|source| failed(source.into()))?);
        let renamed = tokio::task::spawn_blocking(move || {
            let folder = file.parent().unwrap_or_else(|| Path::new(""));
            fs_err::create_dir_all(folder)?;
            let mut staged = NamedTempFile::new_in(folder)?;
            staged.write_all(&bytes)?;
            staged.persist(&file).map(drop).map_err(io::Error::from)
        });
        renamed.await.map_err(io::Error::from).and_then(|renamed| renamed).map_err(failed)?;
    }
    Ok(record)
}
