use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::fs::{FileType, TryLockError};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use futures::{StreamExt as _, future, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::task;
use zirbana_docker::{Docker, DockerError, cleared, endpoint, local, observe_expiry, renewed, renewing, swept};
use zirbana_document::{SYSTEM, Scope};
use zirbana_image::{Entry, ImageError, read_entries, read_snapshots, remove_snapshots};
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_supervisor::{Endpoint, State, Trim, held, housekeeping, tidied, timed, trimmed};

use crate::host::processors;
use crate::{DeploymentError, DriverError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn sweep(scope: Scope, home: Option<&Path>) -> Result<(), DeploymentError> {
    let home = home.map_or(EngineHome::System, |home| EngineHome::new(scope, home));
    let bound = processors()?;
    {
        let Some(_lock) = locked(home).await? else { return Ok(()) };
        let (docker, unreached) = match local(SYSTEM, home).await {
            Ok(docker) => (docker, None),
            Err(unreached) => (None, Some(unreached)),
        };
        let outcome = tidy(docker.as_ref(), home, bound).await;
        let failed = iter::chain(outcome.err().into_iter().flatten(), unreached.map(DriverError::from)).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), |failed| Err(DeploymentError::Driver(failed)))
    }
}

pub(crate) async fn tended(home: &Path, bound: NonZero<usize>) {
    let home = EngineHome::User(home);
    match timed(Endpoint::Here(SYSTEM), Scope::User, &housekeeping(home)).await {
        Ok(Some(State::Loaded | State::Unloaded)) => return,
        Ok(None) => (),
        Err(unread) => tracing::warn!(error = %Report::new(unread), "no supervisor answered whether it runs the timer, so this command sweeps in its place"),
    }
    let _lock = match locked(home).await {
        Ok(Some(lock)) => lock,
        Ok(None) => return,
        Err(unlocked) => {
            tracing::warn!(error = %Report::new(unlocked), "the sweep before this command leaves the engine's folder to the next one");
            return;
        }
    };
    let docker = local(SYSTEM, home).await.unwrap_or_else(|unreached| {
        tracing::warn!(error = %Report::new(unreached), "the sweep before this command leaves Docker's objects to the next one");
        None
    });
    if let Err(failed) = tidy(docker.as_ref(), home, bound).await {
        failed.iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the sweep before this command leaves this to the next one, and the command acts"));
    }
}

async fn locked(home: EngineHome<'_>) -> Result<Option<fs_err::File>, DeploymentError> {
    let (folder, lock) = (kept(home, Own::Folder), kept(home, Own::TendLock));
    let file = lock.clone();
    let taking = task::spawn_blocking(move || -> io::Result<Option<fs_err::File>> {
        fs_err::create_dir_all(&folder)?;
        let opened = fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&file)?;
        match opened.try_lock() {
            Ok(()) => Ok(Some(opened)),
            Err(TryLockError::WouldBlock) => {
                tracing::info!(lock = %file.display(), "another sweep holds the lock, so this one leaves the folder to it");
                Ok(None)
            }
            Err(TryLockError::Error(source)) => Err(source),
        }
    });
    taking.await.map_err(io::Error::from).and_then(|taken| taken).map_err(|source| DeploymentError::Io { operation: Operation::Lock(lock), source })
}

async fn tidy(docker: Option<&Docker>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let now = Timestamp::now();
    let trimming = async {
        let rooted = |record: &Path| -> Result<Option<bool>, ImageError> {
            let staging = record.file_name().is_some_and(|name| name.as_bytes().starts_with(b"."));
            if staging { Ok(None) } else { Ok(Some(fs_err::exists(OsStr::from_bytes(&fs_err::read(record)?))?)) }
        };
        let ended = |entries: BTreeMap<String, Entry>| entries.into_iter().filter(|(_, entry)| entry.ended(now)).map(|(key, _)| key).collect::<BTreeSet<_>>();
        let trim = trimmed(SYSTEM, home, &held(SYSTEM, home).await.map_err(DriverError::from)?);
        let snapshots = ended(read_snapshots(home).await.map_err(DriverError::from)?);
        let roots = ended(read_entries(kept(home, Own::In(Subfolder::Roots)), FileType::is_file, rooted).await.map_err(DriverError::from)?);
        let Trim { copies, rotated, removed } = &trim;
        tracing::info!(copies = copies.len(), rotated = rotated.len(), removed = removed.len(), snapshots = snapshots.len(), roots = roots.len(), "trimming the engine's folder");
        let unrooted = stream::iter(roots).map(async |root| match fs_err::tokio::remove_file(kept(home, Own::In(Subfolder::Roots)).join(root)).await {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
            unlinked => unlinked.map_err(DriverError::from),
        });
        let (tidying, clearing, unrooting) = future::join3(tidied(home, trim, bound), remove_snapshots(home, snapshots, bound), unrooted.buffer_unordered(bound.get()).collect::<Vec<_>>()).await;
        let failed = tidying.err().into_iter().flatten().map(DriverError::from).chain(clearing.err().into_iter().flatten().map(DriverError::from));
        NEVec::try_from_vec(failed.chain(unrooting.into_iter().filter_map(Result::err)).collect()).map_or(Ok(()), Err)
    };
    let sweeping = async {
        let Some(docker) = docker else {
            tracing::info!(socket = %endpoint(SYSTEM, home).display(), "Docker does not run, so its objects wait for a sweep that finds it running");
            return Ok(());
        };
        let (mut seen, unread) = observe_expiry(docker, home, bound).await?;
        let renewals = stream::iter(renewing(&seen.containers))
            .map(async |(container, id)| Ok::<_, NEVec<DockerError>>(renewed(docker, &kept(home, Own::Deadline { id }), container, now).await?.map(|record| (id.to_owned(), record))))
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (records, unrenewed): (Vec<_>, Vec<_>) = renewals.into_iter().partition_result();
        seen.deadlines.extend(records.into_iter().flatten());
        tracing::info!(deadlines = seen.deadlines.len(), unrenewed = unrenewed.len(), "renewed expiring containers by their traffic");
        let removing = swept(&seen, now);
        tracing::info!(containers = removing.containers.len(), networks = removing.networks.len(), volumes = removing.volumes.len(), deadlines = removing.deadlines.len(), "sweeping");
        let removals = cleared(docker, home, removing, bound).await;
        let failed = iter::chain(unread, unrenewed.into_iter().flatten()).chain(removals.err().into_iter().flatten()).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    };
    let (folder, objects) = future::join(trimming, sweeping).await;
    let failed = iter::chain(folder.err().into_iter().flatten(), objects.err().into_iter().flatten().map(DriverError::from)).collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
