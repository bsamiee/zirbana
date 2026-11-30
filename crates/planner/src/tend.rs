use core::num::ParseIntError;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use zirbana_document::{Logs, Os, Size};
use zirbana_plan::{EngineHome, HOUSEKEEPING_MINUTES, OWN, Own, SESSION, kept};

use crate::supervisor::{Kind, folder, parsed};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Standing,
    Gone,
    Staging { modified: Timestamp },
}

#[derive(Debug, Default)]
pub struct Held {
    pub copies: BTreeMap<String, PathBuf>,
    pub jobs: BTreeMap<PathBuf, Vec<u8>>,
    pub logs: BTreeMap<String, u64>,
    pub snapshots: BTreeMap<String, Entry>,
    pub roots: BTreeMap<String, Entry>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trim {
    pub copies: BTreeSet<String>,
    pub rotated: BTreeMap<String, u32>,
    pub removed: BTreeSet<String>,
    pub snapshots: BTreeSet<String>,
    pub roots: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn trimmed(os: Os, home: EngineHome<'_>, held: &Held, now: Timestamp) -> Trim {
    fn daemon(file: &str) -> Option<(&str, bool)> {
        let (name, copy) = file.rsplit_once(".log")?;
        let rotated = match copy.strip_prefix('.').map(|digits| (digits.as_bytes().first().copied(), digits.parse::<u32>())) {
            Some((Some(b'1'..=b'9'), Ok(_))) => true,
            Some((Some(_) | None, Ok(_) | Err(ParseIntError { .. }))) | None => false,
        };
        ((name.starts_with(OWN) || name == SESSION) && (copy.is_empty() || rotated)).then_some((name, copy.is_empty()))
    }
    let Held { copies, jobs, logs, snapshots, roots } = held;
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
    let previous = now.as_second().saturating_sub(SignedDuration::from_mins(HOUSEKEEPING_MINUTES.into()).as_secs());
    let ended = |entries: &BTreeMap<String, Entry>| {
        let gone = entries.iter().filter(|(_, entry)| match entry {
            Entry::Standing => false,
            Entry::Gone => true,
            Entry::Staging { modified } => modified.as_second() < previous,
        });
        gone.map(|(key, _)| key.clone()).collect()
    };
    let rotated = logs.iter().filter_map(|(file, length)| {
        let (name, live) = daemon(file)?;
        match carried.get(name) {
            Some((Some(Size(limit)), files)) if live && *length > limit.get() => Some((name.to_owned(), files.unwrap_or(stated.max_files).get() - 1)),
            Some(_) | None => None,
        }
    });
    Trim {
        copies: copies.iter().filter(|(_, copy)| copy.to_str().is_some_and(|program| !named.contains(program))).map(|(version, _)| version.clone()).collect(),
        rotated: rotated.collect(),
        removed: logs.keys().filter(|file| daemon(file).is_some_and(|(name, _)| !carried.contains_key(name))).cloned().collect(),
        snapshots: ended(snapshots),
        roots: ended(roots),
    }
}
