use core::num::ParseIntError;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize as _;
use serde::de::value::{self, StrDeserializer};
use zirbana_types::{Lifetime, Os, Renew, Scope, Size};

use crate::docker::deadline::Record;
use crate::docker::{Label, PROBE};
use crate::folder::{Own, kept};
use crate::supervisor::{OWN, folder, limit, names};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const MINUTES: u8 = 15;

pub const ROTATED: u8 = 4;

// --- [MODELS] --------------------------------------------------------------------------

// --- [SWEEP]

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

// --- [TRIM]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SWEEP]

#[must_use]
pub fn listed() -> [String; 3] { [format!("{}={}", Label::Lifetime, Lifetime::EXPIRING), Label::Session.to_string(), format!("{}={PROBE}", Label::Project)] }

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str)> {
    containers.iter().filter_map(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        let renew = Renew::deserialize(StrDeserializer::<value::Error>::new(label(Label::Renew)?));
        match (container.id.as_deref(), label(Label::Lifetime) == Some(Lifetime::EXPIRING), renew, label(Label::Time)) {
            (Some(id), true, Ok(Renew::Activity), Some(_)) => Some((container, id)),
            (None, _, Ok(Renew::Activity), _) | (_, false, Ok(Renew::Activity), _) | (_, _, Ok(Renew::Activity), None) | (_, _, Err(value::Error { .. }), _) => None,
        }
    })
}

#[must_use]
pub fn swept(observed: &Observed, now: Timestamp) -> Sweep {
    let Observed { containers, networks, volumes, deadlines, answered } = observed;
    let dead = |labels| labelled(labels, Label::Session).is_some() && labelled(labels, Label::Engine).is_some_and(|engine| !answered.contains(engine));
    let previous = now.as_second() - SignedDuration::from_mins(MINUTES.into()).as_secs();
    let judged = containers.iter().filter_map(|container| {
        let id = container.id.as_deref()?;
        let label = |key| labelled(container.labels.as_ref(), key);
        let expiring = label(Label::Lifetime) == Some(Lifetime::EXPIRING);
        let deadline = match (deadlines.get(id), label(Label::Deadline).map(str::parse::<Timestamp>)) {
            (Some(record), _) => Some(record.deadline),
            (None, Some(Ok(deadline))) => Some(deadline),
            (None, Some(Err(jiff::Error { .. })) | None) => None,
        };
        let expired = expiring && deadline.is_none_or(|instant| instant < now);
        let stale = label(Label::Project) == Some(PROBE) && container.created.is_some_and(|created| created < previous);
        Some((id, expiring, expired || stale || dead(container.labels.as_ref())))
    });
    let (removed, staying): (Vec<_>, Vec<_>) = judged.partition(|(_, _, gone)| *gone);
    let holding = staying.into_iter().filter_map(|(id, expiring, _)| expiring.then_some(id)).collect::<BTreeSet<_>>();
    Sweep {
        containers: removed.into_iter().map(|(id, _, _)| id.to_owned()).collect(),
        networks: networks.iter().filter(|network| dead(network.labels.as_ref())).filter_map(|network| network.id.clone()).collect(),
        volumes: volumes.iter().filter(|volume| dead(Some(&volume.labels))).map(|volume| volume.name.clone()).collect(),
        deadlines: deadlines.keys().filter(|id| !holding.contains(id.as_str())).cloned().collect(),
    }
}

fn labelled(labels: Option<&HashMap<String, String>>, label: Label) -> Option<&str> { labels?.get(&label.to_string()).map(String::as_str) }

// --- [TRIM]

#[must_use]
pub fn trimmed(os: Os, scope: Scope, home: &Path, held: &Held) -> Trim {
    fn daemon(file: &str) -> Option<(&str, bool)> {
        let (name, copy) = file.rsplit_once(".log")?;
        let rotated = match copy.strip_prefix('.').map(|digits| (digits.as_bytes().first().copied(), digits.parse::<u8>())) {
            Some((Some(b'1'..=b'9'), Ok(number))) => number <= ROTATED,
            Some((Some(_) | None, Ok(_) | Err(ParseIntError { .. }))) | None => false,
        };
        (name.starts_with(OWN) && (copy.is_empty() || rotated)).then_some((name, copy.is_empty()))
    }
    let Held { copies, jobs, logs } = held;
    let supervisor = folder(os, scope, home);
    let filed = jobs.iter().filter_map(|(path, bytes)| {
        let name = path.file_stem()?.to_str()?;
        (path.parent() == Some(supervisor.as_path()) || *path == kept(scope, home, Own::Job { name })).then(|| (name, limit(os, path, bytes)))
    });
    let carried = filed.fold(BTreeMap::<&str, Option<Size>>::new(), |mut carried, (name, limit)| {
        let stated = carried.entry(name).or_default();
        *stated = stated.or(limit);
        carried
    });
    let named = |copy: &PathBuf| copy.to_str().is_none_or(|program| jobs.values().any(|bytes| names(os, bytes, program)));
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
