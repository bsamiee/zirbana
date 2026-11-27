use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;
use zirbana_types::{Lifetime, Os, Size};

use crate::deadline::Record;
use crate::docker::{DEADLINE, ENGINE, LIFETIME, PROBE, PROJECT, RENEW, SESSION};
use crate::supervisor::{limit, names};

pub(crate) const MINUTES: u8 = 15;

#[must_use]
pub fn listed() -> [String; 3] { [format!("{LIFETIME}={}", Lifetime::EXPIRING), SESSION.to_owned(), format!("{PROJECT}={PROBE}")] }

#[derive(Debug, Default)]
pub struct Observed {
    pub containers: Vec<ContainerSummary>,
    pub networks: Vec<Network>,
    pub volumes: Vec<Volume>,
    pub deadlines: BTreeMap<String, Record>,
    pub answered: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
    pub deadlines: BTreeSet<String>,
}

#[must_use]
pub fn swept(observed: &Observed, now: Timestamp) -> Sweep {
    let Observed { containers, networks, volumes, deadlines, answered } = observed;
    let dead = |labels| labelled(labels, SESSION).is_some() && labelled(labels, ENGINE).is_some_and(|engine| !answered.contains(engine));
    let expiring = |container: &ContainerSummary| labelled(container.labels.as_ref(), LIFETIME) == Some(Lifetime::EXPIRING);
    let previous = now.as_second() - i64::from(MINUTES) * 60;
    let removed = containers.iter().filter(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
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

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str, Timestamp)> {
    containers.iter().filter_map(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        let deadline = label(DEADLINE).filter(|_| label(RENEW).is_some() && label(LIFETIME) == Some(Lifetime::EXPIRING))?;
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a deadline label that reads as no instant gives no deadline to record"))]
        let deadline = deadline.parse().ok()?;
        Some((container, name(container)?, deadline))
    })
}

#[derive(Debug, Default)]
pub struct Held {
    pub copies: BTreeMap<String, PathBuf>,
    pub jobs: BTreeMap<PathBuf, Vec<u8>>,
    pub logs: BTreeMap<String, u64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trim {
    pub copies: BTreeSet<String>,
    pub rotated: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

#[must_use]
pub fn trimmed(os: Os, held: &Held) -> Trim {
    fn daemon(file: &str) -> Option<(&str, bool)> {
        let (name, live) = match file.rsplit_once(".log")? {
            (name, "") => (name, true),
            (name, ".1" | ".2" | ".3" | ".4") => (name, false),
            (_, _) => return None,
        };
        name.starts_with("zirbana.").then_some((name, live))
    }
    let Held { copies, jobs, logs } = held;
    let carried = jobs.iter().filter_map(|(path, bytes)| Some((path.file_stem()?.to_str()?, limit(os, path, bytes))));
    let carried = carried.fold(BTreeMap::<&str, Option<Size>>::new(), |mut carried, (name, limit)| {
        let stated = carried.entry(name).or_default();
        *stated = stated.or(limit);
        carried
    });
    let named = |copy: &PathBuf| copy.to_str().is_none_or(|copy| jobs.values().any(|bytes| names(os, bytes, copy)));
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

fn labelled<'held>(labels: Option<&'held HashMap<String, String>>, key: &str) -> Option<&'held str> { labels?.get(key).map(String::as_str) }

fn name(container: &ContainerSummary) -> Option<&str> { container.names.as_deref()?.first().map(|name| name.trim_start_matches('/')) }
