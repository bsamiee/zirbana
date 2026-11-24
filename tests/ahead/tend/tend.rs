//! What one sweep of `tend` removes, from every object the driver listed by label, the deadline files and engine copies it read, the sockets that
//! answered, and one instant, with no definition read, no socket opened, and no Docker.
//!
//! Written ahead of its code from `DESIGN.md` sections 08.5 and 11, decisions [212], [223], [226], [241], [248], [252], and [432] of its section
//! 16, and `research/phase-05-plan.md` section 03 row [09] and section 04.9. The interface these tests call:
//! - `zirbana_planner::tend::Observed { containers: Vec<ContainerSummary>, networks: Vec<Network>, volumes: Vec<Volume>, deadlines:
//!   BTreeMap<String, Record>, answered: BTreeSet<String>, copies: BTreeSet<String>, named: BTreeSet<String> }`, deriving `Debug` and `Default`:
//!   the objects of `bollard_stubs::models` as Docker lists them, each deadline file by its container's name with no `/`, each engine version whose
//!   session socket answered, each version of the engine's own copies on the host, and each version a job names
//! - `zirbana_planner::tend::Sweep { containers: BTreeSet<String>, networks: BTreeSet<String>, volumes: BTreeSet<String>, copies: BTreeSet<String> }`,
//!   deriving `Debug`, `Default`, `PartialEq`, and `Eq`: the ids of containers and networks, the names of volumes, and the versions of own copies a
//!   sweep removes, which a driver removes in the order of decision [248], containers, then networks, then volumes
//! - `zirbana_planner::tend::swept(observed: &Observed, now: Timestamp) -> Sweep`
//! - `zirbana_planner::supervisor::Record { deadline: Timestamp, received: u64 }`, the deadline file of `tests/ahead/lifetimes/lifetimes.rs`
//! - `Own::Deadline { name }` returns to `Own` with the lifetimes slice, `kept` placing it at `deadlines/<name>` of the engine's folder
//!
//! What a sweep removes (decision [252], the plan's 04.9), each decided by one field of one object:
//! - A container labelled `zirbana.lifetime=expiring`, of any project (the plan's 04.9 row [03]), whose deadline is past `now`: the deadline of its
//!   file where one is held, and its `zirbana.deadline` label otherwise (section 11), a deadline at `now` itself being no past, and one with no
//!   file and no label that reads as an RFC 3339 instant taken as past (decision [432])
//! - A container, network, or volume labelled `zirbana.session` whose `zirbana.engine` names a version absent from `answered`: a socket refused or
//!   unanswered within one second (the plan's 04.9 row [01]), which the driver tries
//! - A container labelled `zirbana.project=probe` (decision [223]) created before the previous sweep, 15 minutes before `now` (the plan's 04.9 row
//!   [02]), a helper created at that instant itself staying, compared in whole seconds, as `ContainerSummary::created` counts them
//! - An own copy whose version no job names (decision [241])
//! - Nothing else
//!
//! Owed to the driver and to `live-tests`: the listing by label (decision [229]), trying each socket, reading each file, removal by force with
//! anonymous volumes (the plan's 04.7 row [04]), and the second half of trial [03].
//!
//! Left open by the specs and the accepted picks, and tested nowhere here:
//! - A deadline file earlier than its container's label, which no renewal writes
//! - Removal of the deadline file of a removed container, and of a file whose container is gone
//! - An object labelled `zirbana.session` with no `zirbana.engine` label
//! - Rotation of daemon logs past `logs.max` (decision [236]), and the timer files of decisions [250] and [251], which this suite does not reach

use core::error::Error;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;
use rstest::rstest;
use zirbana_document::Scope;
use zirbana_planner::supervisor::{Own, Record, kept};
use zirbana_planner::tend::{Observed, Sweep, swept};

/// 2026-11-24T12:00:00Z, the instant of every sweep, as seconds since the epoch.
const NOW: Timestamp = Timestamp::constant(1_795_521_600, 0);

/// 2026-11-24T11:45:00Z, 15 minutes before `NOW`.
const PREVIOUS: i64 = 1_795_520_700;

/// 2025-11-24T12:00:00Z, a year before `NOW`.
const YEAR_AGO: i64 = 1_763_985_600;

/// Labels as Docker holds them.
fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> { pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect() }

/// A container as Docker lists it: its id, its name after Docker's `/`, its labels, and its creation in seconds since the epoch.
fn container(id: &str, name: &str, pairs: &[(&str, &str)], created: i64) -> ContainerSummary {
    ContainerSummary { id: Some(id.to_owned()), names: Some(vec![format!("/{name}")]), labels: Some(labels(pairs)), created: Some(created), ..ContainerSummary::default() }
}

/// An expiring container of `tools.local` named `search` whose label holds this deadline, made a year before.
fn expiring(deadline: &str) -> ContainerSummary {
    container(
        "expiring",
        "zirbana.tools.local.search",
        &[("zirbana.project", "tools.local"), ("zirbana.name", "container:search"), ("zirbana.lifetime", "expiring"), ("zirbana.deadline", deadline)],
        YEAR_AGO,
    )
}

/// The labels of an object a session holds under the label of `up` for `tools`, created by engine 1.4.2 (decisions [212], [248], [361]).
const SESSION: [(&str, &str); 2] = [("zirbana.session", "tools.local"), ("zirbana.engine", "1.4.2")];

/// A session's container, network, and volume, labelled `SESSION`.
fn session_objects() -> Observed {
    Observed {
        containers: vec![container("fixture", "zirbana.session.postgres", &SESSION, YEAR_AGO)],
        networks: vec![Network { id: Some("network-fixture".to_owned()), name: Some("zirbana.session.tools".to_owned()), labels: Some(labels(&SESSION)), ..Network::default() }],
        volumes: vec![Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&SESSION), ..Volume::default() }],
        ..Observed::default()
    }
}

/// A probe helper created at an instant in seconds since the epoch (decision [223]).
fn probe(created: i64) -> ContainerSummary { container("probe", "zirbana-probe-search", &[("zirbana.project", "probe")], created) }

/// A set of texts: ids, names, or versions.
fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|item| (*item).to_owned()).collect() }

/// A sweep that removes these containers alone.
fn removing(containers: &[&str]) -> Sweep { Sweep { containers: set(containers), ..Sweep::default() } }

// --- [EXPIRY]

#[rstest]
#[case::label_past_and_no_file(Observed { containers: vec![expiring("2026-11-24T11:59:59Z")], ..Observed::default() }, removing(&["expiring"]))]
// "past its deadline" (DESIGN [252]): the deadline itself is no past.
#[case::label_at_now_and_no_file(Observed { containers: vec![expiring("2026-11-24T12:00:00Z")], ..Observed::default() }, Sweep::default())]
#[case::label_ahead_and_no_file(Observed { containers: vec![expiring("2026-11-26T12:00:00Z")], ..Observed::default() }, Sweep::default())]
// A renewed deadline is the file's (DESIGN 11, [226]): a label past with a file ahead stays.
#[case::label_past_and_file_ahead(
    Observed {
        containers: vec![expiring("2026-11-24T11:00:00Z")],
        // 2026-11-24T13:00:00Z.
        deadlines: BTreeMap::from([("zirbana.tools.local.search".to_owned(), Record { deadline: Timestamp::constant(1_795_525_200, 0), received: 4096 })]),
        ..Observed::default()
    },
    Sweep::default()
)]
#[case::label_past_and_file_past(
    Observed {
        containers: vec![expiring("2026-11-24T11:00:00Z")],
        // 2026-11-24T11:59:59Z.
        deadlines: BTreeMap::from([("zirbana.tools.local.search".to_owned(), Record { deadline: Timestamp::constant(1_795_521_599, 0), received: 4096 })]),
        ..Observed::default()
    },
    removing(&["expiring"])
)]
// A file of another container's name is no file of this one, so its label decides.
#[case::label_past_and_a_file_of_another_name(
    Observed {
        containers: vec![expiring("2026-11-24T11:00:00Z")],
        deadlines: BTreeMap::from([("zirbana.tools.local.other".to_owned(), Record { deadline: Timestamp::constant(1_795_525_200, 0), received: 4096 })]),
        ..Observed::default()
    },
    removing(&["expiring"])
)]
// A loss fails toward removal (section 11, DESIGN [432]): no label and no file, or a label that reads as no instant, is past.
#[case::no_label_and_no_file(
    Observed {
        containers: vec![container("expiring", "zirbana.tools.local.search", &[("zirbana.project", "tools.local"), ("zirbana.lifetime", "expiring")], YEAR_AGO)],
        ..Observed::default()
    },
    removing(&["expiring"])
)]
#[case::label_unreadable_and_no_file(Observed { containers: vec![expiring("soon")], ..Observed::default() }, removing(&["expiring"]))]
// The lifetime decides alone: a stable container's past deadline label removes nothing (the plan's 04.9[03]).
#[case::stable_with_a_past_deadline_label(
    Observed {
        containers: vec![container("stable", "zirbana.tools.local.search", &[("zirbana.lifetime", "stable"), ("zirbana.deadline", "2026-11-24T11:00:00Z")], YEAR_AGO)],
        ..Observed::default()
    },
    Sweep::default()
)]
// Every expiring container is read, whatever its project, since `tend` runs with no definition (the plan's 04.9[03]).
#[case::expiring_sandbox(
    Observed {
        containers: vec![container("sandbox", "zirbana.sandbox.redis", &[("zirbana.project", "sandbox"), ("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-24T11:00:00Z")], YEAR_AGO)],
        ..Observed::default()
    },
    removing(&["sandbox"])
)]
fn expiring_container_past_the_deadline_in_force_is_removed(#[case] observed: Observed, #[case] want: Sweep) {
    assert_eq!(swept(&observed, NOW), want, "DESIGN [252], 11: now 2026-11-24T12:00:00Z, observed {observed:?}");
}

// --- [SESSIONS]

#[rstest]
#[case::socket_unanswered(&[], Sweep { containers: set(&["fixture"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), copies: BTreeSet::new() })]
#[case::socket_answered(&["1.4.2"], Sweep::default())]
// The socket is the one of the object's own engine (DESIGN [252]): another version's answer keeps nothing of this one.
#[case::socket_of_another_version_answered(
    &["1.5.0"],
    Sweep { containers: set(&["fixture"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), copies: BTreeSet::new() }
)]
fn object_of_a_session_whose_socket_does_not_answer_is_removed(#[case] answered: &[&str], #[case] want: Sweep) {
    let observed = Observed { answered: set(answered), ..session_objects() };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [248], [252]: an engine 1.4.2 container, network, and volume, answered {answered:?}");
}

#[test]
fn objects_of_two_engines_are_removed_by_the_socket_of_each() {
    let pairs = |version: &'static str| [("zirbana.session", "tools.local"), ("zirbana.engine", version)];
    let observed = Observed {
        containers: vec![container("old-engine", "zirbana.session.a", &pairs("1.4.2"), YEAR_AGO), container("new-engine", "zirbana.session.b", &pairs("1.5.0"), YEAR_AGO)],
        answered: set(&["1.5.0"]),
        ..Observed::default()
    };
    assert_eq!(swept(&observed, NOW), removing(&["old-engine"]), "DESIGN [252]: 1.5.0 answered and 1.4.2 did not");
}

// --- [PROBES]

#[rstest]
#[case::created_a_second_before_the_previous_sweep(PREVIOUS - 1, removing(&["probe"]))]
#[case::created_at_the_previous_sweep(PREVIOUS, Sweep::default())]
#[case::created_a_second_after_the_previous_sweep(PREVIOUS + 1, Sweep::default())]
#[case::created_a_year_before(YEAR_AGO, removing(&["probe"]))]
fn probe_helper_older_than_one_sweep_is_removed(#[case] created: i64, #[case] want: Sweep) {
    let observed = Observed { containers: vec![probe(created)], ..Observed::default() };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [223], [252], the plan's 04.9[02]: created {created}, now 2026-11-24T12:00:00Z");
}

// --- [OWN_COPIES]

#[rstest]
#[case::one_copy_no_job_names(&["1.4.2", "1.5.0"], &["1.5.0"], &["1.4.2"])]
#[case::every_copy_named(&["1.4.2", "1.5.0"], &["1.4.2", "1.5.0"], &[])]
#[case::no_job_left(&["1.5.0"], &[], &["1.5.0"])]
// A version a job names with no copy on the host removes nothing.
#[case::named_with_no_copy(&[], &["1.5.0"], &[])]
fn own_copy_no_job_names_is_removed(#[case] copies: &[&str], #[case] named: &[&str], #[case] removed: &[&str]) {
    let observed = Observed { copies: set(copies), named: set(named), ..Observed::default() };
    assert_eq!(swept(&observed, NOW), Sweep { copies: set(removed), ..Sweep::default() }, "DESIGN [241], [252]: copies {copies:?}, named {named:?}");
}

// --- [WHOLE]

#[test]
fn sweep_removes_each_kind_at_once_and_leaves_every_other_object() {
    let observed = Observed {
        containers: vec![
            expiring("2026-11-24T11:00:00Z"),
            container("fixture", "zirbana.session.postgres", &SESSION, YEAR_AGO),
            probe(YEAR_AGO),
            // Each object below carries one field a removal reads, at a value that keeps it.
            container("stable", "zirbana.tools.local.web", &[("zirbana.project", "tools.local"), ("zirbana.lifetime", "stable")], YEAR_AGO),
            container("running-probe", "zirbana-probe-web", &[("zirbana.project", "probe")], PREVIOUS + 60),
            container("live-fixture", "zirbana.session.valkey", &[("zirbana.session", "tools.local"), ("zirbana.engine", "1.5.0")], YEAR_AGO),
            container("unlabelled", "redis", &[], YEAR_AGO),
        ],
        networks: vec![
            Network { id: Some("network-fixture".to_owned()), labels: Some(labels(&SESSION)), ..Network::default() },
            Network { id: Some("network-project".to_owned()), labels: Some(labels(&[("zirbana.project", "tools.local")])), ..Network::default() },
        ],
        volumes: vec![
            Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&SESSION), ..Volume::default() },
            Volume { name: "zirbana.tools.local.main".to_owned(), labels: labels(&[("zirbana.project", "tools.local"), ("zirbana.name", "instance:main")]), ..Volume::default() },
        ],
        answered: set(&["1.5.0"]),
        copies: set(&["1.4.2", "1.5.0"]),
        named: set(&["1.5.0"]),
        ..Observed::default()
    };
    let want = Sweep { containers: set(&["expiring", "fixture", "probe"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), copies: set(&["1.4.2"]) };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [252]: one object of each removal beside one that stays");
}

#[test]
fn sweep_of_nothing_removes_nothing() {
    assert_eq!(swept(&Observed::default(), NOW), Sweep::default(), "no object listed");
}

// --- [OWN_FILES]

#[test]
fn engine_keeps_a_renewed_deadline_on_a_machine_under_its_system_folder() {
    let at = kept(Scope::System, Path::new("/home/dev"), Own::Deadline { name: "zirbana.tools.home.search" });
    assert_eq!(at, PathBuf::from("/var/lib/zirbana/deadlines/zirbana.tools.home.search"), "DESIGN [205], [226]");
}
