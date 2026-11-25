//! The driver's half of a sweep of `tend` on this computer, and of the engine's install of itself.
//!
//! What it lists of Docker by label and reads of the engine's folder and the supervisor's of user scope, the removals and rotations a sweep
//! decides, and the engine's own copy (decisions 229, 236, 241, 248, 252, and 485 to 488).

use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Permissions;
use std::io::{self, BufRead as _, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, future, stream};
use nonempty_collections::NEVec;
use tempfile::NamedTempFile;
use tokio::net::UnixStream;
use tokio::task;
use zirbana_document::Scope;
use zirbana_planner::docker::SESSION;
use zirbana_planner::supervisor::{Own, folder, kept};
use zirbana_planner::tend::{Held, Observed, Sweep, Trim, listed};
use zirbana_resolver::Os;

use crate::docker::{Docker, DriverError, deadline, gone};

/// Each entry of a folder by its name with its kind, none where the folder does not exist, and none whose name opens with a dot, as a file a
/// write by rename stages does until it lands.
async fn entries(place: &Path) -> io::Result<Vec<(String, PathBuf, std::fs::FileType)>> {
    let mut read = match fs_err::tokio::read_dir(place).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        read => read?,
    };
    let mut found = Vec::new();
    while let Some(entry) = read.next_entry().await? {
        if let Some(name) = entry.file_name().to_str().filter(|name| !name.starts_with('.')) {
            found.push((name.to_owned(), entry.path(), entry.file_type().await?));
        }
    }
    Ok(found)
}

/// What a sweep reads of Docker on this computer under a home, with at most `bound` sockets tried at once.
///
/// Docker is listed by the planner's label filters, one listing after another, and a container two filters list is one. Each file of `deadlines`
/// is a deadline record by its container's name, and each socket of `session` answers where a connect ends within one second.
pub async fn observed(docker: &Docker, home: &Path, bound: NonZero<usize>) -> Result<Observed, DriverError> {
    let filtered = |filter: String| Some(HashMap::from([("label".to_owned(), vec![filter])]));
    let mut containers = BTreeMap::new();
    for filter in listed() {
        let listing = docker.list_containers(Some(ListContainersOptions { all: true, filters: filtered(filter), ..ListContainersOptions::default() })).await?;
        containers.extend(listing.into_iter().filter_map(|container| Some((container.id.clone()?, container))));
    }
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: filtered(SESSION.to_owned()) })).await?;
    let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filtered(SESSION.to_owned()) })).await?;
    let place = kept(Scope::User, home, Own::Folder);
    let mut deadlines = BTreeMap::new();
    for (name, file, _) in entries(&place.join("deadlines")).await?.into_iter().filter(|(_, _, kind)| kind.is_file()) {
        deadlines.extend(deadline::held(&file).await?.map(|record| (name, record)));
    }
    let sockets = entries(&place.join("session")).await?.into_iter().filter_map(|(name, path, _)| Some((name.strip_suffix(".sock")?.to_owned(), path)));
    let answered = stream::iter(sockets)
        .map(async |(version, path)| {
            #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 252: a socket that refuses a connect or gives no answer within one second is a dead session's"))]
            let answered = matches!(tokio::time::timeout(Duration::from_secs(1), UnixStream::connect(path)).await, Ok(Ok(_)));
            answered.then_some(version)
        })
        .buffer_unordered(bound.get())
        .filter_map(ready)
        .collect()
        .await;
    Ok(Observed { containers: containers.into_values().collect(), networks, volumes: volumes.volumes.unwrap_or_default(), deadlines, answered })
}

/// What a sweep reads of the engine's folder and the supervisor's of user scope under a home (decisions 241, 485, and 486).
///
/// Each folder of `engine` is a copy by its version, each file named under `zirbana.` of the supervisor's folder and of the engine's `daemons` is
/// read whole, and each file of `logs` is listed with its length.
pub async fn held(os: Os, home: &Path) -> io::Result<Held> {
    let place = kept(Scope::User, home, Own::Folder);
    let copies = entries(&place.join("engine")).await?.into_iter().filter(|(_, _, kind)| kind.is_dir());
    let copies = copies.map(|(version, _, _)| (version.clone(), kept(Scope::User, home, Own::Engine { version: &version }))).collect();
    let mut jobs = BTreeMap::new();
    for folder in [folder(os, Scope::User, home), place.join("daemons")] {
        for (_, path, _) in entries(&folder).await?.into_iter().filter(|(name, _, kind)| kind.is_file() && name.starts_with("zirbana.")) {
            jobs.insert(path.clone(), fs_err::tokio::read(path).await?);
        }
    }
    let mut logs = BTreeMap::new();
    for (name, path, _) in entries(&place.join("logs")).await?.into_iter().filter(|(_, _, kind)| kind.is_file()) {
        logs.insert(name, fs_err::tokio::metadata(path).await?.len());
    }
    Ok(Held { copies, jobs, logs })
}

/// Removes what a sweep decides of Docker and its deadline files under a home, with at most `bound` removals at once, each kind once the one before
/// it ended with no failure.
///
/// Each container goes by force with its anonymous volumes, then each network, then each volume (decision 248), where an object Docker answers
/// 404 for is gone already, then each deadline file (decision 487).
pub async fn cleared(docker: &Docker, home: &Path, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let Sweep { containers, networks, volumes, deadlines } = sweep;
    let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    each(containers, bound, async |id| Ok(gone(docker.remove_container(&id, forced.clone()).await).map(drop)?)).await?;
    each(networks, bound, async |id| Ok(gone(docker.remove_network(&id).await).map(drop)?)).await?;
    each(volumes, bound, async |name| Ok(gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop)?)).await?;
    each(deadlines, bound, async |name| removed(&kept(Scope::User, home, Own::Deadline { name: &name })).await).await
}

/// Trims what a sweep decides of the engine's folder under a home, with at most `bound` changes at once, every one tried whatever another met.
///
/// Each own copy's folder goes, and each named file of `logs`. A daemon's log rotates as `logrotate`'s `copytruncate` does (decision 236): its
/// `.3` to `.1` move up one, the fourth falling away, then the live file is copied to `.1` and truncated in place, since launchd and systemd
/// open it before the daemon starts, with `O_APPEND`, and never again, so its next write lands at the start of the file. What the daemon writes
/// between the end of the copy and the truncation is lost, as `logrotate` states of its own.
pub async fn tidied(home: &Path, trim: Trim, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let Trim { copies, rotated, removed: files } = trim;
    let place = kept(Scope::User, home, Own::Folder);
    let unnamed = each(copies, bound, async |version| match fs_err::tokio::remove_dir_all(place.join("engine").join(version)).await {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    });
    let rotations = each(rotated, bound, async |name| {
        let log = kept(Scope::User, home, Own::Log { name: &name });
        for number in (1..4).rev() {
            match fs_err::tokio::rename(log.with_added_extension(number.to_string()), log.with_added_extension((number + 1).to_string())).await {
                Err(gone) if gone.kind() == io::ErrorKind::NotFound => (),
                renamed => renamed?,
            }
        }
        let truncated = task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(true).write(true).open(&log)?;
            io::copy(&mut live, &mut fs_err::File::create(log.with_added_extension("1"))?)?;
            live.set_len(0)
        });
        Ok(truncated.await.map_err(io::Error::from)??)
    });
    let logs = each(files, bound, async |file| removed(&place.join("logs").join(file)).await);
    let failed = <[_; 3]>::from(future::join3(unnamed, rotations, logs).await).into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

/// Whether the engine's own copy at `copy` holds the bytes of the program at `engine`, read side by side as streams, none where no copy is
/// (decision 488).
pub async fn current(engine: &Path, copy: &Path) -> io::Result<bool> {
    let (engine, copy) = (engine.to_owned(), copy.to_owned());
    let compared = task::spawn_blocking(move || {
        let copy = match fs_err::File::open(&copy) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(false),
            copy => copy?,
        };
        let engine = fs_err::File::open(&engine)?;
        if engine.metadata()?.len() != copy.metadata()?.len() {
            return Ok(false);
        }
        let (mut engine, mut copy) = (BufReader::new(engine), BufReader::new(copy));
        loop {
            let (one, other) = (engine.fill_buf()?, copy.fill_buf()?);
            let length = one.len().min(other.len());
            match (length, one.get(..length) == other.get(..length)) {
                (0, _) => return Ok(one.is_empty() && other.is_empty()),
                (_, false) => return Ok(false),
                (_, true) => (engine.consume(length), copy.consume(length)),
            };
        }
    });
    compared.await.map_err(io::Error::from)?
}

/// Writes the program at `engine` to its own copy at `copy` (decisions 241 and 488).
///
/// The bytes go to a file beside it at mode 0755, then by rename in place of any copy there, so a timer that runs the copy while it is written runs
/// the one before or the one after.
pub async fn copied(engine: &Path, copy: &Path) -> io::Result<()> {
    let (engine, copy) = (engine.to_owned(), copy.to_owned());
    let written = task::spawn_blocking(move || {
        let place = copy.parent().unwrap_or_else(|| Path::new("."));
        fs_err::create_dir_all(place)?;
        let mut staged = NamedTempFile::new_in(place)?;
        io::copy(&mut fs_err::File::open(&engine)?, &mut staged)?;
        staged.as_file().set_permissions(Permissions::from_mode(0o755))?;
        staged.persist(&copy).map(drop).map_err(io::Error::from)
    });
    written.await.map_err(io::Error::from)?
}

/// The bytes of each of these files that exists, by its path.
pub async fn contents(paths: impl IntoIterator<Item = &Path>) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut held = BTreeMap::new();
    for path in paths {
        match fs_err::tokio::read(path).await {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => (),
            bytes => {
                held.insert(path.to_owned(), bytes?);
            }
        }
    }
    Ok(held)
}

/// Runs `removal` on each item, at most `bound` at once, joining every failure.
async fn each(items: BTreeSet<String>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DriverError>) -> Result<(), NEVec<DriverError>> {
    let failed = stream::iter(items).map(|item| removal(item)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

/// Removes a file, one already gone standing.
async fn removed(file: &Path) -> Result<(), DriverError> {
    match fs_err::tokio::remove_file(file).await {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    }
}
