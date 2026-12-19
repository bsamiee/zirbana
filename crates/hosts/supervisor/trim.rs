use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use futures::{StreamExt, future, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use tokio::task;
use validated::Validated;
use zirbana_document::{Logs, Os, Size};
use zirbana_plan::{EngineHome, OWN, Own, SESSION, Subfolder, kept};

use crate::control::{entries, named};
use crate::daemon::{Kind, folder, parsed};
use crate::{Endpoint, SupervisorError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Held {
    pub copies: BTreeMap<String, PathBuf>,
    pub jobs: BTreeMap<PathBuf, Vec<u8>>,
    pub logs: BTreeMap<String, u64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trim {
    pub copies: BTreeSet<String>,
    pub rotated: BTreeMap<String, BTreeSet<NonZero<u32>>>,
    pub removed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn trimmed(os: Os, home: EngineHome<'_>, held: &Held) -> Trim {
    let Held { copies, jobs, logs } = held;
    let supervisor = folder(os, home);
    let read = jobs.iter().filter_map(|(path, bytes)| Some((path, Kind::of(path)?, bytes)));
    let claims = read.flat_map(|(path, kind, bytes)| {
        let filed = parsed(kind, bytes);
        let owner = path.file_stem().and_then(|stem| stem.to_str()).filter(|name| match (os, kind) {
            (Os::Macos, Kind::List) => path.parent() == Some(supervisor.as_path()) || *path == kept(home, Own::Job { name }),
            (Os::Linux, Kind::Service) => path.parent() == Some(supervisor.as_path()),
            (Os::Linux, Kind::List) | (Os::Macos, Kind::Service) | (_, Kind::Environment | Kind::Timer) => false,
        });
        iter::chain(filed.words.into_iter().map(Either::Left), owner.map(|name| Either::Right((name, filed.logs))))
    });
    let session = Either::Right((SESSION, Some(Logs::default())));
    let (named, limits): (BTreeSet<_>, BTreeMap<_, _>) = claims.chain([session]).partition_map(core::convert::identity);
    let entries = logs.iter().filter_map(|(file, &length)| {
        let (name, suffix) = file.rsplit_once(".log")?;
        let index = match suffix.strip_prefix('.').map(|digits| (digits.as_bytes().first().copied(), digits.parse::<u32>())) {
            None if suffix.is_empty() => Some(0),
            Some((Some(b'1'..=b'9'), Ok(number))) => Some(number),
            Some((Some(_) | None, Ok(_) | Err(ParseIntError { .. }))) | None => None,
        }?;
        (name.starts_with(OWN) || name == SESSION).then_some((name, (index, file, length)))
    });
    let managed = entries.into_group_map().into_iter().filter_map(|(name, files)| match limits.get(name) {
        Some(Some(Logs { max_size: Size(bytes), max_files })) => {
            let past = matches!(files.first(), Some((0, _, length)) if *length > bytes.get());
            Some((name, files, past, max_files.get()))
        }
        Some(None) => None,
        None => Some((name, files, false, 0)),
    });
    let actions = managed.flat_map(|(name, files, past, count)| {
        let rotate = past.then(|| {
            let targets = files.iter().filter_map(|(index, _, _)| index.checked_add(1)).filter(|&next| next < count).filter_map(NonZero::new).collect();
            Either::Left((name.to_owned(), targets))
        });
        let expired = files.into_iter().filter(move |(index, _, _)| *index >= count).map(|(_, file, _)| Either::Right(file.clone()));
        iter::chain(rotate, expired)
    });
    let (rotated, removed) = actions.partition_map(core::convert::identity);
    Trim { copies: copies.iter().filter(|(_, copy)| copy.to_str().is_some_and(|program| !named.contains(program))).map(|(version, _)| version.clone()).collect(), rotated, removed }
}

pub async fn held(os: Os, home: EngineHome<'_>) -> Result<Held, NEVec<SupervisorError>> {
    let (engine, supervisor, daemons, log_folder) = (kept(home, Own::In(Subfolder::Engine)), folder(os, home), kept(home, Own::In(Subfolder::Daemons)), kept(home, Own::In(Subfolder::Logs)));
    let (versions, definitions, stored, sizes) = future::join4(entries(&engine), named(Endpoint::Here(os), &supervisor, OWN), named(Endpoint::Here(os), &daemons, OWN), entries(&log_folder)).await;
    let (engines, jobs, logged) = Validated::from(versions)
        .map4(Validated::from(definitions), Validated::from(stored), Validated::from(sizes), |engines, listed, local, logged| (engines, iter::chain(listed, local).collect(), logged))
        .ok()?;
    let copies = engines.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let copies = copies.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), kept(home, Own::Engine { version })))).collect();
    let logs = logged.into_iter().filter(|(_, metadata)| metadata.is_file()).filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), metadata.len()))).collect();
    Ok(Held { copies, jobs, logs })
}

pub async fn tidied(home: EngineHome<'_>, trim: Trim, bound: NonZero<usize>) -> Result<(), NEVec<SupervisorError>> {
    let gone = |removal: io::Result<()>| match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok::<_, SupervisorError>(removal?),
    };
    let Trim { copies, rotated, removed } = trim;
    let folders = stream::iter(copies).map(async |version| gone(fs_err::tokio::remove_dir_all(kept(home, Own::In(Subfolder::Engine)).join(version)).await));
    let files = stream::iter(removed).map(async |file| gone(fs_err::tokio::remove_file(kept(home, Own::In(Subfolder::Logs)).join(file)).await));
    let rotations = stream::iter(rotated).map(async |(name, targets)| {
        let log = kept(home, Own::Log { name: &name });
        task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(!targets.is_empty()).write(true).open(&log)?;
            let backup = |number: u32| log.with_added_extension(number.to_string());
            targets.into_iter().rev().try_for_each(|target| match target.get() {
                1 => crate::control::staged(&backup(1), live.metadata()?.permissions().mode(), &mut live).map_err(SupervisorError::from),
                number => gone(fs_err::rename(backup(number - 1), backup(number))),
            })?;
            Ok::<_, SupervisorError>(live.set_len(0)?)
        })
        .await
        .map_err(io::Error::from)?
    });
    let bounded = bound.get();
    let tidying = stream::select(folders.buffer_unordered(bounded), stream::select(files.buffer_unordered(bounded), rotations.buffer_unordered(bounded)));
    let failed = tidying.filter_map(async |tidied| tidied.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
