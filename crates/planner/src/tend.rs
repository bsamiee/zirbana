use core::num::ParseIntError;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize as _;
use serde::de::value::{self, StrDeserializer};
use zirbana_document::{Duration, LifetimeDiscriminants, Logs, Os, Refusal, Renew, Size};
use zirbana_plan::HOUSEKEEPING_MINUTES;
use zirbana_plan::folder::{EngineHome, OWN, Own, SESSION, kept};

use crate::docker::deadline::{Record, due};
use crate::docker::{HELPER, Label, labelled};
use crate::supervisor::{Kind, folder, parsed};

// --- [CONSTANTS] -----------------------------------------------------------------------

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

// --- [SWEEP]

#[must_use]
pub fn filters() -> [String; 3] { [format!("{}={}", Label::Lifetime, LifetimeDiscriminants::Expiring), Label::Session.to_string(), format!("{}={HELPER}", Label::Project)] }

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str)> {
    containers.iter().filter_map(|container| {
        let labels = container.labels.as_ref();
        let renew = Renew::deserialize(StrDeserializer::<value::Error>::new(labelled(labels, Label::Renew)?));
        match (container.id.as_deref(), ending(labels), renew, labelled(labels, Label::Time)) {
            (Some(id), Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), Some(_)) => Some((container, id)),
            (None, _, Ok(Renew::Activity), _)
            | (_, None | Some(LifetimeDiscriminants::Ephemeral | LifetimeDiscriminants::Stable), Ok(Renew::Activity), _)
            | (_, Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), None)
            | (_, _, Err(value::Error { .. }), _) => None,
        }
    })
}

#[must_use]
pub fn swept(observed: &Observed, now: Timestamp) -> Sweep {
    let Observed { containers, networks, volumes, deadlines, answered } = observed;
    let dead = |labels| labelled(labels, Label::Session).is_some() && labelled(labels, Label::Engine).is_some_and(|engine| !answered.contains(engine));
    let previous = now.as_second().saturating_sub(SignedDuration::from_mins(HOUSEKEEPING_MINUTES.into()).as_secs());
    let judged = containers.iter().filter_map(|container| {
        let (id, labels) = (container.id.as_deref()?, container.labels.as_ref());
        let expiring = matches!(ending(labels), Some(LifetimeDiscriminants::Expiring));
        let expired = expiring && due(deadlines.get(id), labels).is_none_or(|instant| instant < now);
        let lasts = match labelled(labels, Label::Time).map(str::parse::<Duration>) {
            Some(Ok(time)) => time.as_ref().as_secs(),
            Some(Err(
                Refusal::Value { rule: _, found: _ }
                | Refusal::Duplicate { subject: _, by: _ }
                | Refusal::Unresolved { subject: _, names: _, within: _ }
                | Refusal::Unhonored { subject: _, field: _, by: _, within: _ }
                | Refusal::Cycle { daemon: _, within: _ },
            ))
            | None => 0,
        };
        let helper = labelled(labels, Label::Project) == Some(HELPER);
        let stale = helper && container.created.is_some_and(|created| created.saturating_add(lasts) < previous);
        Some((id, expiring, expired || stale || dead(labels)))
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

fn ending(labels: Option<&HashMap<String, String>>) -> Option<LifetimeDiscriminants> {
    match labelled(labels, Label::Lifetime).map(|text| LifetimeDiscriminants::deserialize(StrDeserializer::<value::Error>::new(text))) {
        Some(Ok(ending)) => Some(ending),
        Some(Err(value::Error { .. })) | None => None,
    }
}

// --- [TRIM]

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
