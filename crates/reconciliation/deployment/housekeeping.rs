use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::fs::FileType;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use futures::{FutureExt, StreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use tokio::task;
use zirbana_docker::{Docker, cleared, endpoint, local, observe_expiry, renewed, renewing, swept};
use zirbana_document::{SYSTEM, Scope};
use zirbana_image::{Entry, ImageError, read_entries, read_snapshots, remove_snapshots};
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_supervisor::{Endpoint, Trim, held, housekeeping, tidied, timed, trimmed};

use crate::host::{processors, tried};
use crate::{DeploymentError, DriverError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn sweep(scope: Scope, home: Option<&Path>) -> Result<(), DeploymentError> {
    let home = home.map_or(EngineHome::System, |home| EngineHome::new(scope, home));
    let bound = processors()?;
    match locked(home).await? {
        None => Ok(()),
        Some(_lock) => {
            let (docker, unreached) = match local(SYSTEM, home).await {
                Ok(docker) => (docker, None),
                Err(unreached) => (None, Some(unreached)),
            };
            let outcome = tidy(docker.as_ref(), home, bound).await;
            let failed = iter::chain(outcome.err().into_iter().flatten(), unreached.map(DriverError::from)).collect::<Vec<_>>();
            NEVec::try_from_vec(failed).map_or(Ok(()), |failed| Err(DeploymentError::Driver(failed)))
        }
    }
}

pub(crate) async fn tended(home: &Path, bound: NonZero<usize>) {
    let home = EngineHome::User(home);
    let timer = timed(Endpoint::Here(SYSTEM), Scope::User, &housekeeping(home)).await.unwrap_or_else(|unread| {
        tracing::warn!(error = %Report::new(unread), "no supervisor answered whether it runs the timer, so this command sweeps in its place");
        None
    });
    let lock = future::OptionFuture::from(timer.is_none().then(|| locked(home)))
        .await
        .transpose()
        .unwrap_or_else(|unlocked| {
            tracing::warn!(error = %Report::new(unlocked), "the sweep before this command leaves the engine's folder to the next one");
            None
        })
        .flatten();
    future::OptionFuture::from(lock.map(async |_lock| {
        let docker = local(SYSTEM, home).await.unwrap_or_else(|unreached| {
            tracing::warn!(error = %Report::new(unreached), "the sweep before this command leaves Docker's objects to the next one");
            None
        });
        tidy(docker.as_ref(), home, bound).await.err().into_iter().flatten().for_each(|failure| {
            tracing::warn!(error = %Report::new(failure), "the sweep before this command leaves this to the next one, and the command acts");
        });
    }))
    .await;
}

async fn locked(home: EngineHome<'_>) -> Result<Option<fs_err::File>, DeploymentError> {
    let lock = kept(home, Own::TendLock);
    let taken = task::spawn_blocking(move || -> Result<Option<fs_err::File>, DeploymentError> {
        let held = tried(&lock, fs_err::File::try_lock)?;
        held.is_none().then(|| tracing::info!(lock = %lock.display(), "another sweep holds the lock, so this one leaves the folder to it"));
        Ok(held)
    });
    taken.await.map_err(io::Error::from)?
}

async fn tidy(docker: Option<&Docker>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let now = Timestamp::now();
    let trimming = async {
        let rooted = |record: &Path| -> Result<Option<bool>, ImageError> {
            let staging = record.file_name().is_some_and(|name| name.as_bytes().starts_with(b"."));
            if staging { Ok(None) } else { Ok(Some(fs_err::exists(OsStr::from_bytes(&fs_err::read(record)?))?)) }
        };
        let ended = |entries: BTreeMap<String, Entry>| entries.into_iter().filter(|(_, entry)| entry.ended(now)).map(|(key, _)| key).collect::<BTreeSet<_>>();
        let trim = trimmed(SYSTEM, home, &held(SYSTEM, home).await.map_err(|errors| errors.into_nonempty_iter().map(DriverError::from).collect::<NEVec<_>>())?);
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
    let sweeping = future::OptionFuture::from(docker.map(async |client| {
        let (mut seen, unread) = observe_expiry(client, home, bound).await?;
        let renewals = stream::iter(renewing(&seen.containers))
            .map(async |(container, id)| {
                renewed(client, &kept(home, Own::Deadline { id }), container, now).await.map(|record| record.map(|record| (id.to_owned(), record))).map_err(|failure| (id, failure))
            })
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (records, unrenewed): (Vec<_>, Vec<_>) = renewals.into_iter().partition_result();
        seen.deadlines.extend(records.into_iter().flatten());
        tracing::info!(deadlines = seen.deadlines.len(), unrenewed = unrenewed.len(), "renewed expiring containers by their traffic");
        let mut removing = swept(&seen, now);
        let pending = unrenewed.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>();
        removing.containers.retain(|id| !pending.contains(id.as_str()));
        removing.deadlines.retain(|id| !pending.contains(id.as_str()));
        tracing::info!(containers = removing.containers.len(), sessions = removing.sessions.len(), deadlines = removing.deadlines.len(), "sweeping");
        let removals = cleared(client, home, removing, bound).await;
        let failed = iter::chain(unread, unrenewed.into_iter().flat_map(|(_, errors)| errors)).chain(removals.err().into_iter().flatten()).collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    }))
    .map(|result| {
        result.unwrap_or_else(|| {
            tracing::info!(socket = %endpoint(SYSTEM, home).display(), "Docker does not run, so its objects wait for a sweep that finds it running");
            Ok(())
        })
    });
    let (folder, objects) = future::join(trimming, sweeping).await;
    let failed = iter::chain(folder.err().into_iter().flatten(), objects.err().into_iter().flatten().map(DriverError::from)).collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
