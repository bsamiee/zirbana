use core::iter;
use core::num::NonZero;
use std::error::Report;
use std::fs::TryLockError;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::{StreamExt as _, future, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use tokio::task;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::sweep::{cleared, observed, renewed};
use zirbana_drivers::docker::{Docker, reached};
use zirbana_drivers::supervisor::{On, held, tidied, timed};
use zirbana_planner::docker::endpoint;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::tend;
use zirbana_planner::tend::{Trim, renewing, swept, trimmed};
use zirbana_types::Scope;

use crate::error::{EngineError, Operation};
use crate::host::{SYSTEM, processors, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(scope: Scope, home: &Path) -> Result<(), EngineError> {
    let bound = processors()?;
    runtime()?.block_on(async {
        let Some(_lock) = locked(scope, home).await? else { return Ok(()) };
        let (docker, unreached) = match running(home).await {
            Ok(docker) => (docker, None),
            Err(unreached) => (None, Some(unreached)),
        };
        let outcome = sweep(docker.as_ref(), scope, home, bound).await;
        let failed = iter::chain(outcome.err().into_iter().flatten(), unreached).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), |failed| Err(EngineError::Driver(failed)))
    })
}

pub(crate) async fn tended(home: &Path, bound: NonZero<usize>) {
    match timed(On::Here(SYSTEM), Scope::User, &tend(Scope::User, home)).await {
        Ok(Some(_)) => return,
        Ok(None) => (),
        Err(unread) => tracing::warn!(error = %Report::new(unread), "no supervisor answered whether it runs the timer, so this command sweeps in its place"),
    }
    let _lock = match locked(Scope::User, home).await {
        Ok(Some(lock)) => lock,
        Ok(None) => return,
        Err(unlocked) => {
            tracing::warn!(error = %Report::new(unlocked), "the sweep before this command leaves the engine's folder to the next one");
            return;
        }
    };
    let docker = running(home).await.unwrap_or_else(|unreached| {
        tracing::warn!(error = %Report::new(unreached), "the sweep before this command leaves Docker's objects to the next one");
        None
    });
    if let Err(failed) = sweep(docker.as_ref(), Scope::User, home, bound).await {
        failed.iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the sweep before this command leaves this to the next one, and the command acts"));
    }
}

async fn locked(scope: Scope, home: &Path) -> Result<Option<fs_err::File>, EngineError> {
    let (folder, lock) = (kept(scope, home, Own::Folder), kept(scope, home, Own::TendLock));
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
    taking.await.map_err(io::Error::from).and_then(|taken| taken).map_err(|source| EngineError::Io { operation: Operation::Lock(lock), source })
}

async fn running(home: &Path) -> Result<Option<Docker>, DriverError> {
    let socket = endpoint(SYSTEM, home);
    match UnixStream::connect(&socket).await {
        Ok(_) => Ok(Some(reached(&socket)?)),
        Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            tracing::info!(socket = %socket.display(), "Docker does not run, so its objects wait for a sweep that finds it running");
            Ok(None)
        }
        Err(source) => Err(DriverError::Unreached { socket, source }),
    }
}

async fn sweep(docker: Option<&Docker>, scope: Scope, home: &Path, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let now = Timestamp::now();
    let trimming = async {
        let trim = trimmed(SYSTEM, scope, home, &held(SYSTEM, scope, home).await?, now);
        let Trim { copies, rotated, removed, snapshots, roots } = &trim;
        tracing::info!(copies = copies.len(), rotated = rotated.len(), removed = removed.len(), snapshots = snapshots.len(), roots = roots.len(), "trimming the engine's folder");
        tidied(scope, home, trim, bound).await
    };
    let sweeping = async {
        let Some(docker) = docker else { return Ok(()) };
        let (mut seen, unread) = observed(docker, scope, home, bound).await?;
        let renewals = stream::iter(renewing(&seen.containers))
            .map(async |(container, id)| Ok::<_, NEVec<DriverError>>(renewed(docker, &kept(scope, home, Own::Deadline { id }), container, now).await?.map(|record| (id.to_owned(), record))))
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (records, unrenewed): (Vec<_>, Vec<_>) = renewals.into_iter().partition_result();
        seen.deadlines.extend(records.into_iter().flatten());
        tracing::info!(deadlines = seen.deadlines.len(), unrenewed = unrenewed.len(), "renewed expiring containers by their traffic");
        let removing = swept(&seen, now);
        tracing::info!(containers = removing.containers.len(), networks = removing.networks.len(), volumes = removing.volumes.len(), deadlines = removing.deadlines.len(), "sweeping");
        let removals = cleared(docker, scope, home, removing, bound).await;
        let failed = iter::chain(unread, unrenewed.into_iter().flatten()).chain(removals.err().into_iter().flatten()).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    };
    let (folder, objects) = future::join(trimming, sweeping).await;
    let failed = iter::chain(folder.err(), objects.err()).flatten().collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
