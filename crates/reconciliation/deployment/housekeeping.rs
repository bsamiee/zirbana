use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use tokio::task;
use zirbana_docker::deadline::renewed;
use zirbana_docker::endpoint::{Docker, endpoint, local};
use zirbana_docker::DockerError;
use zirbana_docker::sweep::{cleared, observe_expiry, renewing, swept};
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_image::ImageError;
use zirbana_image::snapshot::{Entry, read_snapshots, remove_snapshots};
use zirbana_document::host::paths::{EngineHome, Location, Directory};
use zirbana_document::host::HOUSEKEEPING_MINUTES;
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::housekeeping::{Trim, apply_trim, housekeeping, observe, plan_trim};
use zirbana_supervisor::schedule::status;

use crate::host::{processors, tried};
use crate::{DeploymentError, DriverError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn sweep(home: EngineHome<'_>) -> Result<(), DeploymentError> { sweep_home(home, processors()?).await }

pub(crate) async fn tended(home: &Path, bound: NonZero<usize>) {
    let home = EngineHome::User(home);
    let timer = status(Endpoint::Here(SYSTEM), Scope::User, &housekeeping(home)).await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), "could not observe the housekeeping timer");
        None
    });
    OptionFuture::from((!timer.is_some_and(|timer| timer.armed())).then(async || {
        sweep_home(home, bound).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "housekeeping could not finish"));
    }))
    .await;
}

async fn sweep_home(home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let lock = home.path(Location::MaintenanceLock);
    let guarding = task::spawn_blocking(move || {
        tried(&lock, fs_err::File::try_lock).inspect(|held| {
            if held.is_none() {
                tracing::info!(lock = %lock.display(), "another sweep holds the lock");
            }
        })
    })
    .await
    .map_err(io::Error::from)??;
    let Some(_holding) = guarding else { return Ok(()) };
    let now = Timestamp::now();
    let retention = SignedDuration::from_mins(HOUSEKEEPING_MINUTES.into());
    let supervisor = async {
        let trim = plan_trim(SYSTEM, home, &observe(SYSTEM, home).await?);
        let Trim { copies, rotated, removed } = &trim;
        tracing::info!(copies = copies.len(), rotated = rotated.len(), removed = removed.len(), "trimming supervisor files");
        apply_trim(home, trim).await
    };
    let snapshots = async {
        let cache = home.path(Location::Directory(Directory::Snapshots));
        let deleted = read_snapshots(&cache).await?.into_iter().filter_map(|(key, entry)| entry.ended(now, retention).then_some(key)).collect::<BTreeSet<_>>();
        tracing::info!(snapshots = deleted.len(), "clearing expired snapshots");
        remove_snapshots(&cache, deleted, bound).await
    };
    let objects = async {
        match local(SYSTEM, home).await? {
            Some(docker) => sweep_docker(&docker, home, now, bound).await,
            None => {
                tracing::info!(socket = %endpoint(SYSTEM, home).display(), "Docker does not run");
                Ok(())
            }
        }
    };
    let (supervisor, snapshots, roots, docker) = tokio::join!(supervisor, snapshots, sweep_roots(home, now, retention, bound), objects);
    let failures = supervisor
        .err()
        .into_iter()
        .flatten()
        .map(DriverError::from)
        .chain(snapshots.err().into_iter().flatten().map(DriverError::from))
        .chain(roots.err().into_iter().flatten().map(DriverError::from))
        .chain(docker.err().into_iter().flatten().map(DriverError::from))
        .collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Driver(failures)))
}

async fn sweep_roots(home: EngineHome<'_>, now: Timestamp, retention: SignedDuration, bound: NonZero<usize>) -> Result<(), NEVec<ImageError>> {
    let folder = home.path(Location::Directory(Directory::Roots));
    let (deleted, read_failures) = task::spawn_blocking(move || -> Result<(Vec<PathBuf>, Vec<ImageError>), ImageError> {
        let listed = match fs_err::read_dir(&folder) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), Vec::new())),
            listed => listed?,
        };
        let outcomes = listed.filter_map(|read| {
            let judged: Result<Option<PathBuf>, ImageError> = (|| {
                let item = read?;
                item.file_type()?
                    .is_file()
                    .then(|| item.path())
                    .map(|path| {
                        let standing = (!item.file_name().as_bytes().starts_with(b"."))
                            .then(|| -> io::Result<bool> { fs_err::exists(OsStr::from_bytes(&fs_err::read(&path)?)) })
                            .transpose()?;
                        Ok(Entry::read(&path, standing)?.ended(now, retention).then_some(path))
                    })
                    .transpose()
                    .map(Option::flatten)
            })();
            match judged {
                Err(ImageError::Io(absent)) if absent.kind() == io::ErrorKind::NotFound => None,
                other => other.transpose(),
            }
        });
        Ok(outcomes.partition_result())
    })
    .await
    .map_err(|source| ImageError::Io(source.into()))??;
    tracing::info!(roots = deleted.len(), "clearing expired root records");
    let removals = stream::iter(deleted)
        .map(async |path| fs_err::tokio::remove_file(path).await)
        .buffered(bound.get())
        .filter_map(async |removed| removed.err().filter(|error| error.kind() != io::ErrorKind::NotFound).map(ImageError::from))
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(read_failures.into_iter().chain(removals).collect()).map_or(Ok(()), Err)
}

async fn sweep_docker(docker: &Docker, home: EngineHome<'_>, now: Timestamp, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let (mut seen, unread) = observe_expiry(docker, home, bound).await?;
    let eligible = renewing(&seen.containers).filter(|&(_, id)| !seen.unread_deadlines.contains(id));
    let (records, unrenewed): (Vec<_>, Vec<_>) = stream::iter(eligible)
        .map(async |(container, id)| {
            renewed(docker, &home.path(Location::Deadline { id }), container, now).await.map(|record| record.map(|record| (id.to_owned(), record))).map_err(|failure| (id, failure))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    seen.deadlines.extend(records.into_iter().flatten());
    seen.unread_deadlines.extend(unrenewed.iter().map(|(id, _)| (*id).to_owned()));
    let targets = swept(&seen, now);
    tracing::info!(containers = targets.containers.len(), sessions = targets.sessions.len(), deadlines = targets.deadlines.len(), "clearing Docker objects");
    let removed = cleared(docker, home, targets, now, bound).await;
    let failures = unread.into_iter().chain(unrenewed.into_iter().flat_map(|(_, errors)| errors)).chain(removed.err().into_iter().flatten()).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}
