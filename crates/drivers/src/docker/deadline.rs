use std::io::{self, Write as _};
use std::path::Path;

use bollard::models::ContainerSummary;
use bollard::query_parameters::StatsOptions;
use futures::TryStreamExt as _;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use zirbana_planner::deadline::{Record, renewal};

use super::{Docker, DriverError};

pub(crate) async fn held(file: &Path) -> Result<Option<Record>, DriverError> {
    let failed = |source| DriverError::Record { file: file.to_owned(), source };
    let bytes = match fs_err::tokio::read(file).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(None),
        bytes => bytes.map_err(failed)?,
    };
    zirbana_types::read(&bytes).map(Some).map_err(|source| failed(io::Error::new(io::ErrorKind::InvalidData, source)))
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, deadline: Timestamp, now: Timestamp) -> Result<Option<Record>, DriverError> {
    let failed = |source| DriverError::Record { file: file.to_owned(), source };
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
