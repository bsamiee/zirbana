//! What one sweep of `tend` renews, removes, and rotates on a host.
//!
//! Each decision reads what a driver listed by label and read of the engine's folder and the supervisor's, and one instant (`DESIGN.md` sections
//! 08.5 and 11, decisions 228, 236, 241, 252, 432, and 485 to 487). What it decides of Docker and what it decides of the folders are two values,
//! so a host whose Docker does not answer still has its logs rotated.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;
use zirbana_resolver::Os;
use zirbana_types::{Lifetime, Size};

use crate::deadline::Record;
use crate::docker::{DEADLINE, ENGINE, LIFETIME, PROBE, PROJECT, RENEW, SESSION};
use crate::supervisor::limit;

/// Minutes between two sweeps, at which the timer of each host runs `tend` (decision 250).
pub(crate) const MINUTES: u8 = 15;

/// The label filters a driver lists containers by, one listing each: expiring, of a session, and a probe helper (decisions 223, 229, and 252).
#[must_use]
pub fn listed() -> [String; 3] { [format!("{LIFETIME}={}", Lifetime::EXPIRING), SESSION.to_owned(), format!("{PROJECT}={PROBE}")] }

/// What a driver observed of Docker on a host for one sweep, with the deadline files and session sockets that judge it.
#[derive(Debug, Default)]
pub struct Observed {
    /// Each container labelled expiring, of a session, or a probe helper, as Docker lists it.
    pub containers: Vec<ContainerSummary>,
    /// Each network and volume labelled as a session's.
    pub networks: Vec<Network>,
    pub volumes: Vec<Volume>,
    /// Each deadline file, by its container's name with no `/` (decision 226).
    pub deadlines: BTreeMap<String, Record>,
    /// Each engine version whose session socket answered within one second.
    pub answered: BTreeSet<String>,
}

/// What a sweep removes of Docker and of its deadline files: the ids of containers and networks, the names of volumes, and the names of deadline
/// files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
    pub deadlines: BTreeSet<String>,
}

/// What a sweep at `now` removes of what was observed (decisions 252 and 487).
///
/// An expiring container goes past its deadline, that of its file where one is held, earlier than its label or later, and of its label otherwise,
/// a deadline that reads as no instant being past (decision 432). An object of a session goes where the socket of the engine its label names did
/// not answer, one that names no engine staying, a probe helper where it was created before the previous sweep in whole seconds, and a deadline
/// file where no container listed as expiring holds its name, so the file of a container this sweep removes goes at the next.
#[must_use]
pub fn swept(observed: &Observed, now: Timestamp) -> Sweep {
    let Observed { containers, networks, volumes, deadlines, answered } = observed;
    let dead = |labels| labelled(labels, SESSION).is_some() && labelled(labels, ENGINE).is_some_and(|engine| !answered.contains(engine));
    let expiring = |container: &ContainerSummary| labelled(container.labels.as_ref(), LIFETIME) == Some(Lifetime::EXPIRING);
    let previous = now.as_second() - i64::from(MINUTES) * 60;
    let removed = containers.iter().filter(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        // A container Docker lists with no name holds no file, and its label decides.
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a deadline label that reads as no instant is past"))]
        let deadline = || name(container).and_then(|name| deadlines.get(name)).map(|record| record.deadline).or_else(|| label(DEADLINE)?.parse().ok());
        (expiring(container) && deadline().is_none_or(|deadline| deadline < now))
            || dead(container.labels.as_ref())
            || (label(PROJECT) == Some(PROBE) && container.created.is_some_and(|created| created < previous))
    });
    let holding = containers.iter().filter(|container| expiring(container)).filter_map(name).collect::<BTreeSet<_>>();
    Sweep {
        containers: removed.filter_map(|container| container.id.clone()).collect(),
        networks: networks.iter().filter(|network| dead(network.labels.as_ref())).filter_map(|network| network.id.clone()).collect(),
        volumes: volumes.iter().filter(|volume| dead(Some(&volume.labels))).map(|volume| volume.name.clone()).collect(),
        deadlines: deadlines.keys().filter(|file| !holding.contains(file.as_str())).cloned().collect(),
    }
}

/// Each listed container that traffic renews, an expiring one whose `renew` is stated (decision 212), with Docker's name for it and the deadline
/// of its label, which a first sweep records (decision 228).
///
/// A container whose label reads as no instant gives no deadline to record, and a sweep removes it where no file is held (decision 432).
pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str, Timestamp)> {
    containers.iter().filter_map(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        let deadline = label(DEADLINE).filter(|_| label(RENEW).is_some() && label(LIFETIME) == Some(Lifetime::EXPIRING))?;
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a deadline label that reads as no instant gives no deadline to record"))]
        let deadline = deadline.parse().ok()?;
        Some((container, name(container)?, deadline))
    })
}

/// What a driver read of the engine's folder and the supervisor's of one scope for one sweep.
#[derive(Debug, Default)]
pub struct Held {
    /// Each of the engine's own copies, by its version, with its path (decision 241).
    pub copies: BTreeMap<String, PathBuf>,
    /// Each file named under `zirbana.` of the scope's supervisor folders, the supervisor's own and the engine's `daemons`, by path, with its
    /// bytes.
    pub jobs: BTreeMap<PathBuf, Vec<u8>>,
    /// Each file of the engine's `logs` folder, by its name, with its length in bytes.
    pub logs: BTreeMap<String, u64>,
}

/// What a sweep trims of the engine's folder: the versions of own copies it removes, the names of daemons whose log it rotates, and the names of
/// files of `logs` it removes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trim {
    pub copies: BTreeSet<String>,
    pub rotated: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

/// What a sweep trims of what was held (decisions 236, 241, 485, and 486).
///
/// A held file carries the daemon named by its file's name before its extension, with the limit the first of its files that states one holds.
/// An own copy goes where no held file holds its path, a daemon's log `<name>.log` rotates once its length passes its limit, and every file
/// `<name>.log` and `<name>.log.1` to `<name>.log.4` of a `<name>` under `zirbana.` that no held file carries goes.
#[must_use]
pub fn trimmed(os: Os, held: &Held) -> Trim {
    /// A file of a daemon's log by that daemon's name, and whether it is the live file, which holds no number after `.log`.
    fn daemon(file: &str) -> Option<(&str, bool)> {
        let (name, live) = match file.rsplit_once(".log")? {
            (name, "") => (name, true),
            (name, ".1" | ".2" | ".3" | ".4") => (name, false),
            (_, _) => return None,
        };
        name.starts_with("zirbana.").then_some((name, live))
    }
    let Held { copies, jobs, logs } = held;
    let carried = jobs.iter().filter_map(|(path, bytes)| Some((path.file_stem()?.to_str()?, limit(os, bytes))));
    let carried = carried.fold(BTreeMap::<&str, Option<Size>>::new(), |mut carried, (name, limit)| {
        let stated = carried.entry(name).or_default();
        *stated = stated.or(limit);
        carried
    });
    let named = |copy: &PathBuf| {
        let copy = copy.as_os_str().as_encoded_bytes();
        jobs.values().any(|bytes| bytes.windows(copy.len()).any(|window| window == copy))
    };
    Trim {
        copies: copies.iter().filter(|(_, copy)| !named(copy)).map(|(version, _)| version.clone()).collect(),
        rotated: logs
            .iter()
            .filter_map(|(file, length)| match daemon(file)? {
                (name, true) if carried.get(name).copied().flatten().is_some_and(|Size(limit)| *length > limit.get()) => Some(name.to_owned()),
                (_, _) => None,
            })
            .collect(),
        removed: logs.keys().filter(|file| daemon(file).is_some_and(|(name, _)| !carried.contains_key(name))).cloned().collect(),
    }
}

/// The value of one label of an object Docker listed.
fn labelled<'held>(labels: Option<&'held HashMap<String, String>>, key: &str) -> Option<&'held str> { labels?.get(key).map(String::as_str) }

/// Docker's name for a listed container, with no `/`.
fn name(container: &ContainerSummary) -> Option<&str> { container.names.as_deref()?.first().map(|name| name.trim_start_matches('/')) }
