use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::NEVec;
use tokio::task;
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
    pub rotated: BTreeMap<String, u32>,
    pub removed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn trimmed(os: Os, home: EngineHome<'_>, held: &Held) -> Trim {
    fn daemon(file: &str) -> Option<(&str, bool)> {
        let (name, copy) = file.rsplit_once(".log")?;
        let rotated = match copy.strip_prefix('.').map(|digits| (digits.as_bytes().first().copied(), digits.parse::<u32>())) {
            Some((Some(b'1'..=b'9'), Ok(_))) => true,
            Some((Some(_) | None, Ok(_) | Err(ParseIntError { .. }))) | None => false,
        };
        ((name.starts_with(OWN) || name == SESSION) && (copy.is_empty() || rotated)).then_some((name, copy.is_empty()))
    }
    let Held { copies, jobs, logs } = held;
    let supervisor = folder(os, home);
    let read = jobs.iter().filter_map(|(path, bytes)| Some((path, path.file_stem()?.to_str()?, parsed(Kind::of(path)?, bytes)))).collect::<Vec<_>>();
    let named = read.iter().flat_map(|(_, _, filed)| &filed.words).map(String::as_str).collect::<BTreeSet<_>>();
    let owned = read.iter().filter(|(path, name, _)| path.parent() == Some(supervisor.as_path()) || **path == kept(home, Own::Job { name }));
    let stated = Logs::default();
    let carried = owned.fold(BTreeMap::from([(SESSION, (Some(stated.max_size), Some(stated.max_files)))]), |mut carried, (_, name, filed)| {
        let (limit, files) = carried.entry(*name).or_default();
        (*limit, *files) = (limit.or(filed.limit), files.or(filed.files));
        carried
    });
    let rotated = logs.iter().filter_map(|(file, &length)| {
        let (name, live) = daemon(file)?;
        match carried.get(name) {
            Some((Some(Size(limit)), files)) if live && length > limit.get() => Some((name.to_owned(), files.unwrap_or(stated.max_files).get() - 1)),
            Some(_) | None => None,
        }
    });
    Trim {
        copies: copies.iter().filter(|(_, copy)| copy.to_str().is_some_and(|program| !named.contains(program))).map(|(version, _)| version.clone()).collect(),
        rotated: rotated.collect(),
        removed: logs.keys().filter(|file| daemon(file).is_some_and(|(name, _)| !carried.contains_key(name))).cloned().collect(),
    }
}

pub async fn held(os: Os, home: EngineHome<'_>) -> Result<Held, SupervisorError> {
    let engines = entries(&kept(home, Own::In(Subfolder::Engine))).await?;
    let copies = engines.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let copies = copies.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), kept(home, Own::Engine { version })))).collect();
    let mut jobs = named(Endpoint::Here(os), &folder(os, home), OWN).await?;
    jobs.append(&mut named(Endpoint::Here(os), &kept(home, Own::In(Subfolder::Daemons)), OWN).await?);
    let logged = entries(&kept(home, Own::In(Subfolder::Logs))).await?.into_iter().filter(|(_, metadata)| metadata.is_file());
    let logs = logged.filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), metadata.len()))).collect();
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
    let rotations = stream::iter(rotated).map(async |(name, count)| {
        let log = kept(home, Own::Log { name: &name });
        stream::iter((1..count).rev().map(Ok))
            .try_for_each(async |number| gone(fs_err::tokio::rename(log.with_added_extension(number.to_string()), log.with_added_extension((number + 1).to_string())).await))
            .await?;
        let truncated = task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(true).write(true).open(&log)?;
            let mode = live.metadata()?.permissions();
            crate::control::staged(&log.with_added_extension("1"), mode.mode(), &mut live)?;
            live.set_len(0)
        });
        Ok::<_, SupervisorError>(truncated.await.map_err(io::Error::from)??)
    });
    let bounded = bound.get();
    let tidying = stream::select(folders.buffer_unordered(bounded), stream::select(files.buffer_unordered(bounded), rotations.buffer_unordered(bounded)));
    let failed = tidying.filter_map(async |tidied| tidied.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}
