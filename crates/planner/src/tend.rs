//! What one sweep of `tend` renews and removes on a host.
//!
//! Each decision reads what a driver listed by label and read of the engine's folder, and one instant (`DESIGN.md` sections 08.5 and 11,
//! decisions 228, 241, 252, and 432).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;

use crate::docker::{DEADLINE, LIFETIME, PROJECT, RENEW};
use crate::supervisor::Record;

/// Minutes between two sweeps, at which the timer of each host runs `tend` (decision 250).
pub(crate) const MINUTES: u8 = 15;

/// The label of an object a session holds, by which a driver lists networks and volumes (decision 248).
pub const SESSION: &str = "zirbana.session";

/// The values of `zirbana.lifetime` and `zirbana.project` a sweep reads (decisions 212 and 223).
const EXPIRING: &str = "expiring";
const PROBE: &str = "probe";

/// The label filters a driver lists containers by, one listing each: expiring, of a session, and a probe helper (decisions 223, 229, and 252).
#[must_use]
pub fn listed() -> [String; 3] { [format!("{LIFETIME}={EXPIRING}"), SESSION.to_owned(), format!("{PROJECT}={PROBE}")] }

/// What a driver observed of a host for one sweep.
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
    /// Each version of the engine's own copies on the host, and each version a job names (decision 241).
    pub copies: BTreeSet<String>,
    pub named: BTreeSet<String>,
}

/// What a sweep removes: the ids of containers and networks, the names of volumes, and the versions of own copies.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
    pub copies: BTreeSet<String>,
}

/// What a sweep at `now` removes of what was observed (decision 252).
///
/// An expiring container goes past its deadline, that of its file where one is held and of its label otherwise, a deadline that reads as no
/// instant being past (decision 432). An object of a session goes where the socket of the engine its label names did not answer, a probe helper
/// where it was created before the previous sweep in whole seconds, and an own copy where no job names its version.
#[must_use]
pub fn swept(observed: &Observed, now: Timestamp) -> Sweep {
    /// The label of the engine whose session process holds an object (decision 248).
    const ENGINE: &str = "zirbana.engine";
    let Observed { containers, networks, volumes, deadlines, answered, copies, named } = observed;
    let dead = |labels| labelled(labels, SESSION).is_some() && labelled(labels, ENGINE).is_some_and(|engine| !answered.contains(engine));
    let removed = containers.iter().filter(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a deadline label that reads as no instant is past"))]
        let deadline = || deadlines.get(name(container)?).map(|record| record.deadline).or_else(|| label(DEADLINE)?.parse().ok());
        let previous = now.as_second() - i64::from(MINUTES) * 60;
        (label(LIFETIME) == Some(EXPIRING) && deadline().is_none_or(|deadline| deadline < now))
            || dead(container.labels.as_ref())
            || (label(PROJECT) == Some(PROBE) && container.created.is_some_and(|created| created < previous))
    });
    Sweep {
        containers: removed.filter_map(|container| container.id.clone()).collect(),
        networks: networks.iter().filter(|network| dead(network.labels.as_ref())).filter_map(|network| network.id.clone()).collect(),
        volumes: volumes.iter().filter(|volume| dead(Some(&volume.labels))).map(|volume| volume.name.clone()).collect(),
        copies: copies - named,
    }
}

/// Each listed container that traffic renews, an expiring one whose `renew` is stated (decision 212), with Docker's name for it and the deadline
/// of its label, which a first sweep records (decision 228).
///
/// A container whose label reads as no instant gives no deadline to record, and a sweep removes it where no file is held (decision 432).
pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str, Timestamp)> {
    containers.iter().filter_map(|container| {
        let label = |key| labelled(container.labels.as_ref(), key);
        let deadline = label(DEADLINE).filter(|_| label(RENEW).is_some() && label(LIFETIME) == Some(EXPIRING))?;
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a deadline label that reads as no instant gives no deadline to record"))]
        let deadline = deadline.parse().ok()?;
        Some((container, name(container)?, deadline))
    })
}

/// The value of one label of an object Docker listed.
fn labelled<'held>(labels: Option<&'held HashMap<String, String>>, key: &str) -> Option<&'held str> { labels?.get(key).map(String::as_str) }

/// Docker's name for a listed container, with no `/`.
fn name(container: &ContainerSummary) -> Option<&str> { container.names.as_deref()?.first().map(|name| name.trim_start_matches('/')) }
