use core::iter;
use core::num::NonZero;
use std::error::Report;
use std::fs::TryLockError;
use std::io;
use std::path::Path;

use futures::{StreamExt as _, future, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::task;
use zirbana_docker::{Docker, DockerError, cleared, endpoint, local, observe_expiry, renewed, renewing, swept};
use zirbana_document::{SYSTEM, Scope};
use zirbana_drivers::DriverError;
use zirbana_drivers::supervisor::{On, held, tidied, timed};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_planner::supervisor::{State, tend};
use zirbana_planner::tend::{Trim, trimmed};

use crate::error::{EngineError, Operation};
use crate::host::{processors, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(scope: Scope, home: Option<&Path>) -> Result<(), EngineError> {
    let home = home.map_or(EngineHome::System, |home| EngineHome::new(scope, home));
    let bound = processors()?;
    runtime()?.block_on(async {
        let Some(_lock) = locked(home).await? else { return Ok(()) };
        let (docker, unreached) = match local(SYSTEM, home).await {
            Ok(docker) => (docker, None),
            Err(unreached) => (None, Some(unreached)),
        };
        let outcome = sweep(docker.as_ref(), home, bound).await;
        let failed = iter::chain(outcome.err().into_iter().flatten(), unreached.map(DriverError::from)).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), |failed| Err(EngineError::Driver(failed)))
    })
}

pub(crate) async fn tended(home: &Path, bound: NonZero<usize>) {
    let home = EngineHome::User(home);
    match timed(On::Here(SYSTEM), Scope::User, &tend(home)).await {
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
    if let Err(failed) = sweep(docker.as_ref(), home, bound).await {
        failed.iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the sweep before this command leaves this to the next one, and the command acts"));
    }
}

async fn locked(home: EngineHome<'_>) -> Result<Option<fs_err::File>, EngineError> {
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
    taking.await.map_err(io::Error::from).and_then(|taken| taken).map_err(|source| EngineError::Io { operation: Operation::Lock(lock), source })
}

async fn sweep(docker: Option<&Docker>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let now = Timestamp::now();
    let trimming = async {
        let trim = trimmed(SYSTEM, home, &held(SYSTEM, home).await?, now);
        let Trim { copies, rotated, removed, snapshots, roots } = &trim;
        tracing::info!(copies = copies.len(), rotated = rotated.len(), removed = removed.len(), snapshots = snapshots.len(), roots = roots.len(), "trimming the engine's folder");
        tidied(home, trim, bound).await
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
