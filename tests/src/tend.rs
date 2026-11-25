//! What one sweep of `tend` renews, removes, and rotates, from every object the driver listed by label, the deadline files and sockets it read,
//! the engine's copies, the supervisor files, and the daemons' logs it read of one scope, and one instant, with no definition read, no socket
//! opened, and no Docker.
//!
//! Written from `DESIGN.md` sections 08.3 row 09, 08.5, and 11, decisions [212], [223], [226], [228], [236], [241], [248], [250], [252], [432], and
//! [485] to [487] of its section 16, and `research/phase-05-plan.md` section 03 row [09] and section 04.9. The interface these tests call, in
//! `zirbana_planner::tend`:
//! - `Observed { containers, networks, volumes, deadlines, answered }`: the objects of `bollard_stubs::models` as Docker lists them, each deadline
//!   file by its container's name with no `/`, and each engine version whose session socket answered
//! - `Sweep { containers, networks, volumes, deadlines }`: the ids of containers and networks, the names of volumes, and the names of deadline
//!   files a sweep removes, which a driver removes in the order of decisions [248] and [487], containers, networks, volumes, then deadline files
//! - `swept(observed, now) -> Sweep`
//! - `renewing(containers)`: each listed container traffic renews (decision [228]), with Docker's name for it and its label's deadline
//! - `Held { copies, jobs, logs }`: each own copy by its version with its path, each file named under `zirbana.` of the scope's supervisor folders,
//!   the supervisor's own and the engine's `daemons`, by path with its bytes, and each file of the engine's `logs` folder by name with its length
//! - `Trim { copies, rotated, removed }`: the versions of own copies a sweep removes, the names of daemons whose log it rotates, and the names of
//!   files of `logs` it removes
//! - `trimmed(os, held) -> Trim`
//!
//! What a sweep removes of Docker (decision [252], the plan's 04.9), each decided by one field of one object:
//! - A container labelled `zirbana.lifetime=expiring`, of any project (the plan's 04.9 row [03]), whose deadline is past `now`: the deadline of its
//!   file where one is held, earlier than its label or later (decision [487]), and its `zirbana.deadline` label otherwise (section 11), a deadline
//!   at `now` itself being no past, and one with no file and no label that reads as an RFC 3339 instant taken as past (decision [432])
//! - A container, network, or volume labelled `zirbana.session` whose `zirbana.engine` names a version absent from `answered`: a socket refused or
//!   unanswered within one second (the plan's 04.9 row [01]), which the driver tries, and one with no `zirbana.engine` kept (decision [487])
//! - A container labelled `zirbana.project=probe` (decision [223]) created before the previous sweep, 15 minutes before `now` (decision [250], the
//!   plan's 04.9 row [02]), a helper created at that instant itself staying, compared in whole seconds, as `ContainerSummary::created` counts them
//! - Each deadline file whose name no listed container labelled expiring holds (decision [487]), so the file of a container this sweep removes goes
//!   at the next sweep, once no listing holds it
//!
//! What a sweep trims of the engine's folder (decisions [236], [241], [485], [486]):
//! - An own copy whose path no held file holds
//! - The log `<name>.log` of a daemon whose held file holds a limit, the integer key `ZirbanaLogsMaxSize` of a property list's root dictionary on a
//!   Mac and `LogsMaxSize=` of a unit's section `[X-Zirbana]` on Linux, rotated once its length passes that limit, `<name>` being the file's name
//!   before its extension
//! - Each file `<name>.log` and `<name>.log.1` to `<name>.log.4` of a `<name>` under `zirbana.` that no held file carries, and nothing else
//!
//! Owed to the driver and to `live-tests`: the listing by label (decision [229]), trying each socket, reading each file, the renewal of decision
//! [228] itself, removal by force with anonymous volumes (the plan's 04.7 row [04]), the second half of trial [03], and a rotation's copy and
//! truncate under a supervisor that holds the file open.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::PathBuf;

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;
use rstest::rstest;
use zirbana_document::DocumentError;
use zirbana_planner::deadline::Record;
use zirbana_planner::docker::{DEADLINE, ENGINE, LIFETIME, PROBE, PROJECT, RENEW, SESSION, TIME};
use zirbana_planner::supervisor::{files, prefixed};
use zirbana_planner::tend::{Held, Observed, Sweep, Trim, renewing, swept, trimmed};
use zirbana_resolver::{Os, Resources, resolved};
use zirbana_types::{Lifetime, Name, Refusal};

use crate::document::golden;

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
    container("expiring", "zirbana.tools.local.search", &[(PROJECT, "tools.local"), ("zirbana.name", "container:search"), (LIFETIME, Lifetime::EXPIRING), (DEADLINE, deadline)], YEAR_AGO)
}

/// A deadline file of a container of this name whose record holds this instant in seconds since the epoch.
fn deadline_file(name: &str, second: i64) -> BTreeMap<String, Record> { BTreeMap::from([(name.to_owned(), Record { deadline: Timestamp::constant(second, 0), received: 4096 })]) }

/// The labels of an object a session holds under the label of `up` for `tools`, created by engine 1.4.2 (decisions [212], [248], [361]).
const HELD: [(&str, &str); 2] = [(SESSION, "tools.local"), (ENGINE, "1.4.2")];

/// A session's container, network, and volume, labelled `HELD`.
fn session_objects() -> Observed {
    Observed {
        containers: vec![container("fixture", "zirbana.session.postgres", &HELD, YEAR_AGO)],
        networks: vec![Network { id: Some("network-fixture".to_owned()), name: Some("zirbana.session.tools".to_owned()), labels: Some(labels(&HELD)), ..Network::default() }],
        volumes: vec![Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&HELD), ..Volume::default() }],
        ..Observed::default()
    }
}

/// A probe helper created at an instant in seconds since the epoch (decision [223]).
fn probe(created: i64) -> ContainerSummary { container("probe", "zirbana-probe-search", &[(PROJECT, PROBE)], created) }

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
// A renewed deadline is the file's (DESIGN 11, [226]): a label past with a file ahead stays, 2026-11-24T13:00:00Z.
#[case::label_past_and_file_ahead(
    Observed { containers: vec![expiring("2026-11-24T11:00:00Z")], deadlines: deadline_file("zirbana.tools.local.search", 1_795_525_200), ..Observed::default() },
    Sweep::default()
)]
// 2026-11-24T11:59:59Z.
#[case::label_past_and_file_past(
    Observed { containers: vec![expiring("2026-11-24T11:00:00Z")], deadlines: deadline_file("zirbana.tools.local.search", 1_795_521_599), ..Observed::default() },
    removing(&["expiring"])
)]
// A file earlier than its container's label stays in force (DESIGN [487]): a label ahead with a file past goes.
#[case::label_ahead_and_file_past(
    Observed { containers: vec![expiring("2026-11-26T12:00:00Z")], deadlines: deadline_file("zirbana.tools.local.search", 1_795_521_599), ..Observed::default() },
    removing(&["expiring"])
)]
// A file of another container's name is no file of this one, so its label decides, and the file no listed container holds goes (DESIGN [487]).
#[case::label_past_and_a_file_of_another_name(
    Observed { containers: vec![expiring("2026-11-24T11:00:00Z")], deadlines: deadline_file("zirbana.tools.local.other", 1_795_525_200), ..Observed::default() },
    Sweep { containers: set(&["expiring"]), deadlines: set(&["zirbana.tools.local.other"]), ..Sweep::default() }
)]
// A container Docker lists with no name holds no file, so its label decides.
#[case::nameless_with_its_label_ahead(Observed { containers: vec![ContainerSummary { names: None, ..expiring("2026-11-26T12:00:00Z") }], ..Observed::default() }, Sweep::default())]
// A loss fails toward removal (section 11, DESIGN [432]): no label and no file, or a label that reads as no instant, is past.
#[case::no_label_and_no_file(
    Observed {
        containers: vec![container("expiring", "zirbana.tools.local.search", &[(PROJECT, "tools.local"), (LIFETIME, Lifetime::EXPIRING)], YEAR_AGO)],
        ..Observed::default()
    },
    removing(&["expiring"])
)]
#[case::label_unreadable_and_no_file(Observed { containers: vec![expiring("soon")], ..Observed::default() }, removing(&["expiring"]))]
// The lifetime decides alone: a stable container's past deadline label removes nothing (the plan's 04.9[03]).
#[case::stable_with_a_past_deadline_label(
    Observed {
        containers: vec![container("stable", "zirbana.tools.local.search", &[(LIFETIME, "stable"), (DEADLINE, "2026-11-24T11:00:00Z")], YEAR_AGO)],
        ..Observed::default()
    },
    Sweep::default()
)]
// Every expiring container is read, whatever its project, since `tend` runs with no definition (the plan's 04.9[03]).
#[case::expiring_sandbox(
    Observed {
        containers: vec![container("sandbox", "zirbana.sandbox.redis", &[(PROJECT, "sandbox"), (LIFETIME, Lifetime::EXPIRING), (DEADLINE, "2026-11-24T11:00:00Z")], YEAR_AGO)],
        ..Observed::default()
    },
    removing(&["sandbox"])
)]
fn expiring_container_past_the_deadline_in_force_is_removed(#[case] observed: Observed, #[case] want: Sweep) {
    assert_eq!(swept(&observed, NOW), want, "DESIGN [252], [487], 11: now 2026-11-24T12:00:00Z, observed {observed:?}");
}

// --- [SESSIONS]

#[rstest]
#[case::socket_unanswered(&[], Sweep { containers: set(&["fixture"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), ..Sweep::default() })]
#[case::socket_answered(&["1.4.2"], Sweep::default())]
// The socket is the one of the object's own engine (DESIGN [252]): another version's answer keeps nothing of this one.
#[case::socket_of_another_version_answered(
    &["1.5.0"],
    Sweep { containers: set(&["fixture"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), ..Sweep::default() }
)]
fn object_of_a_session_whose_socket_does_not_answer_is_removed(#[case] answered: &[&str], #[case] want: Sweep) {
    let observed = Observed { answered: set(answered), ..session_objects() };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [248], [252]: an engine 1.4.2 container, network, and volume, answered {answered:?}");
}

// The session label decides (DESIGN [252]): a container that names an engine and holds no session is no session's.
#[test]
fn object_naming_an_engine_with_no_session_label_is_left() {
    let observed = Observed { containers: vec![container("project", "zirbana.tools.local.web", &[(PROJECT, "tools.local"), (ENGINE, "1.4.2")], YEAR_AGO)], ..Observed::default() };
    assert_eq!(swept(&observed, NOW), Sweep::default(), "DESIGN [252]: engine 1.4.2 named, no socket answered, no `zirbana.session`");
}

// The engine label names the socket (DESIGN [487]): a session's objects that name no engine are kept, whatever answered.
#[test]
fn object_of_a_session_naming_no_engine_is_kept() {
    let session = [(SESSION, "tools.local")];
    let observed = Observed {
        containers: vec![container("fixture", "zirbana.session.postgres", &session, YEAR_AGO)],
        networks: vec![Network { id: Some("network-fixture".to_owned()), labels: Some(labels(&session)), ..Network::default() }],
        volumes: vec![Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&session), ..Volume::default() }],
        ..Observed::default()
    };
    assert_eq!(swept(&observed, NOW), Sweep::default(), "DESIGN [487]: a `zirbana.session` container, network, and volume with no `zirbana.engine`");
}

#[test]
fn objects_of_two_engines_are_removed_by_the_socket_of_each() {
    let pairs = |version: &'static str| [(SESSION, "tools.local"), (ENGINE, version)];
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

// --- [DEADLINE_FILES]

/// Decision [487]: a deadline file goes once no container the sweep listed as expiring holds its name, whatever the sweep removes of Docker.
#[rstest]
// 2026-11-26T12:00:00Z, ahead of `NOW`.
#[case::of_a_listed_expiring_container(vec![expiring("2026-11-26T12:00:00Z")], deadline_file("zirbana.tools.local.search", 1_795_694_400), Sweep::default())]
#[case::of_no_listed_container(vec![], deadline_file("zirbana.tools.local.search", 1_795_694_400), Sweep { deadlines: set(&["zirbana.tools.local.search"]), ..Sweep::default() })]
// A container listed as a session's alone is no expiring one, and its session answered, so it stays and the file goes.
#[case::of_a_listed_container_that_is_not_expiring(
    vec![container("fixture", "zirbana.tools.local.search", &HELD, YEAR_AGO)],
    deadline_file("zirbana.tools.local.search", 1_795_694_400),
    Sweep { deadlines: set(&["zirbana.tools.local.search"]), ..Sweep::default() }
)]
// A container this sweep removes was listed, so its file goes at the sweep after, once no listing holds it.
#[case::of_a_container_this_sweep_removes(vec![expiring("2026-11-24T11:00:00Z")], deadline_file("zirbana.tools.local.search", 1_795_521_599), removing(&["expiring"]))]
fn deadline_file_no_listed_expiring_container_holds_is_removed(#[case] containers: Vec<ContainerSummary>, #[case] deadlines: BTreeMap<String, Record>, #[case] want: Sweep) {
    let observed = Observed { containers, deadlines, answered: set(&["1.4.2"]), ..Observed::default() };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [487]: observed {observed:?}");
}

// --- [WHOLE]

#[test]
fn sweep_removes_each_kind_at_once_and_leaves_every_other_object() {
    let observed = Observed {
        containers: vec![
            expiring("2026-11-24T11:00:00Z"),
            container("fixture", "zirbana.session.postgres", &HELD, YEAR_AGO),
            probe(YEAR_AGO),
            // Each object below carries one field a removal reads, at a value that keeps it.
            container("stable", "zirbana.tools.local.web", &[(PROJECT, "tools.local"), (LIFETIME, "stable")], YEAR_AGO),
            container("running-probe", "zirbana-probe-web", &[(PROJECT, PROBE)], PREVIOUS + 60),
            container("live-fixture", "zirbana.session.valkey", &[(SESSION, "tools.local"), (ENGINE, "1.5.0")], YEAR_AGO),
            container("unlabelled", "redis", &[], YEAR_AGO),
        ],
        networks: vec![
            Network { id: Some("network-fixture".to_owned()), labels: Some(labels(&HELD)), ..Network::default() },
            Network { id: Some("network-project".to_owned()), labels: Some(labels(&[(PROJECT, "tools.local")])), ..Network::default() },
        ],
        volumes: vec![
            Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&HELD), ..Volume::default() },
            Volume { name: "zirbana.tools.local.main".to_owned(), labels: labels(&[(PROJECT, "tools.local"), ("zirbana.name", "instance:main")]), ..Volume::default() },
        ],
        deadlines: [deadline_file("zirbana.tools.local.search", 1_795_521_599), deadline_file("zirbana.tools.local.gone", 1_795_694_400)].into_iter().flatten().collect(),
        answered: set(&["1.5.0"]),
    };
    let want =
        Sweep { containers: set(&["expiring", "fixture", "probe"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), deadlines: set(&["zirbana.tools.local.gone"]) };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [252], [487]: one object of each removal beside one that stays");
}

#[test]
fn sweep_of_nothing_removes_nothing() {
    assert_eq!(swept(&Observed::default(), NOW), Sweep::default(), "no object listed");
}

// --- [RENEWAL]

/// The labels of an expiring container of `tools.local` named `search`, with these beside them.
fn renewable(pairs: &[(&str, &str)]) -> ContainerSummary {
    let base = [(PROJECT, "tools.local"), (LIFETIME, Lifetime::EXPIRING)];
    container("search", "zirbana.tools.local.search", &[base.as_slice(), pairs].concat(), YEAR_AGO)
}

/// Traffic renews an expiring container whose `renew` is stated, from its label's deadline where no file is held (decisions [212], [228]).
#[rstest]
// 2026-11-24T11:00:00Z.
#[case::renewed_by_activity(renewable(&[(RENEW, "activity"), (TIME, "1h"), (DEADLINE, "2026-11-24T11:00:00Z")]), Some(1_795_518_000))]
// An expiring container that states no `renew` takes no renewal, and no file a first sweep would write (DESIGN 11).
#[case::no_renew_stated(renewable(&[(DEADLINE, "2026-11-24T11:00:00Z")]), None)]
// A deadline label that reads as no instant gives no deadline to record, and a sweep removes the container (DESIGN [432]).
#[case::deadline_unreadable(renewable(&[(RENEW, "activity"), (TIME, "1h"), (DEADLINE, "soon")]), None)]
#[case::deadline_absent(renewable(&[(RENEW, "activity"), (TIME, "1h")]), None)]
// A stable container renews nothing, whatever its labels hold.
#[case::stable(
    container("stable", "zirbana.tools.local.web", &[(LIFETIME, "stable"), (RENEW, "activity"), (DEADLINE, "2026-11-24T11:00:00Z")], YEAR_AGO),
    None
)]
fn container_renewed_by_activity_is_renewed_from_its_label(#[case] container: ContainerSummary, #[case] want: Option<i64>) {
    let renewed = renewing(core::slice::from_ref(&container)).map(|(_, name, deadline)| (name.to_owned(), deadline.as_second())).collect::<Vec<_>>();
    let want = want.map(|second| ("zirbana.tools.local.search".to_owned(), second)).into_iter().collect::<Vec<_>>();
    assert_eq!(renewed, want, "DESIGN [212], [228], [432]: labels {:?}", container.labels);
}

// --- [ROTATION]

/// The agents folder and the engine's `daemons` folder of the user `dev` on a Mac and on Linux.
const AGENTS: &str = "/Users/dev/Library/LaunchAgents";
const DAEMONS: &str = "/Users/dev/.zirbana/daemons";
const UNITS: &str = "/home/dev/.config/systemd/user";

/// A property list whose root dictionary holds the label `zirbana.tools.local.sync` and these entries after it, as `plutil -convert xml1` writes one.
fn plist(entries: &str) -> Vec<u8> {
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";
    format!("{head}<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>zirbana.tools.local.sync</string>\n{entries}</dict>\n</plist>\n").into_bytes()
}

/// One held file of a folder, by its name, with its bytes.
fn job(folder: &str, name: &str, bytes: Vec<u8>) -> BTreeMap<PathBuf, Vec<u8>> { BTreeMap::from([(PathBuf::from(folder).join(name), bytes)]) }

/// The log of the daemon `sync` of `tools.local` at this length, beside its rotated first file a gibibyte long.
fn sync_log(length: u64) -> BTreeMap<String, u64> { BTreeMap::from([("zirbana.tools.local.sync.log".to_owned(), length), ("zirbana.tools.local.sync.log.1".to_owned(), 1 << 30)]) }

/// A trim that rotates the log of the daemon `sync` of `tools.local` alone.
fn rotating() -> Trim { Trim { rotated: set(&["zirbana.tools.local.sync"]), ..Trim::default() } }

/// The limit of one mebibyte, 1048576 bytes, as each supervisor's file holds it (DESIGN 08.3 row 09, [485]).
const MAC_LIMIT: &str = "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>1048576</integer>\n";
const UNIT_HEAD: &str = "[Unit]\nStartLimitIntervalSec=0\n\n[Service]\nType=exec\nExecStart=/opt/sync/sync\n";

#[rstest]
#[case::past_its_property_list_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_577, rotating())]
// "rotates a file past the limit" (DESIGN [236]): a log at its limit stays as it is.
#[case::at_its_property_list_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_576, Trim::default())]
// A manual daemon's property list sits in the engine's `daemons` folder (DESIGN 08.2 row 01), which is a supervisor folder of its scope.
#[case::past_the_limit_of_a_manual_daemon(Os::Macos, job(DAEMONS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_577, rotating())]
// The limit is a key of the job's own dictionary: a variable of that name is no limit.
#[case::a_variable_named_as_the_limit(
    Os::Macos,
    job(AGENTS, "zirbana.tools.local.sync.plist", plist("\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>ZirbanaLogsMaxSize</key>\n\t\t<integer>1</integer>\n\t</dict>\n")),
    1_048_577,
    Trim::default()
)]
// The limit is an integer key (DESIGN [485]), and text of a number is none.
#[case::a_limit_written_as_text(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist("\t<key>ZirbanaLogsMaxSize</key>\n\t<string>1</string>\n")), 1_048_577, Trim::default())]
// A file that holds no limit, as an engine before decision [485] wrote, leaves its log unrotated and kept.
#[case::a_property_list_with_no_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist("")), 1 << 40, Trim::default())]
#[case::past_its_unit_limit(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=1048576\n").into_bytes()), 1_048_577, rotating())]
#[case::at_its_unit_limit(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=1048576\n").into_bytes()), 1_048_576, Trim::default())]
// The limit is `LogsMaxSize=` of section `[X-Zirbana]` alone (DESIGN [485]): of another section, or a variable of the environment file, it is none.
#[case::the_key_in_another_section(
    Os::Linux,
    job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}LogsMaxSize=1\n\n[X-Zirbana]\n\n[X-Other]\nLogsMaxSize=1\n").into_bytes()),
    1_048_577,
    Trim::default()
)]
#[case::a_variable_of_the_environment_file(Os::Linux, job("/home/dev/.zirbana/daemons", "zirbana.tools.local.sync.env", b"LogsMaxSize=1\n".to_vec()), 1_048_577, Trim::default())]
fn log_past_the_limit_its_supervisor_file_holds_is_rotated(#[case] os: Os, #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] length: u64, #[case] want: Trim) {
    let held = Held { jobs, logs: sync_log(length), ..Held::default() };
    assert_eq!(trimmed(os, &held), want, "DESIGN [236], [485]: a log of {length} bytes on {os:?} beside {:?}", held.jobs.keys().collect::<Vec<_>>());
}

/// What fails a rendering before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Unrendered {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("{0} daemons resolved")]
    Count(usize),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The files `files` renders of the daemon `sync` of `tools.local` whose `logs.maxSize` is one mebibyte, under the user `dev`'s home on a system.
fn rendered(os: Os) -> Result<BTreeMap<PathBuf, Vec<u8>>, Unrendered> {
    let document = golden(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB"}}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, os).map_err(|refusals| refusals.first().clone())?;
    let [daemon] = <[_; 1]>::try_from(daemons).map_err(|daemons| Unrendered::Count(daemons.len()))?;
    let home = match os {
        Os::Macos => "/Users/dev",
        Os::Linux => "/home/dev",
    };
    Ok(files(os, &prefixed(&document.backend, &Name::try_new("local")?), &daemon, home.as_ref())?)
}

/// The limit a daemon states is the one its rendered file gives a sweep, under each supervisor (DESIGN [485]).
#[rstest]
fn log_past_the_limit_its_rendered_file_states_is_rotated(#[values(Os::Macos, Os::Linux)] os: Os) -> Result<(), Unrendered> {
    let jobs = rendered(os)?;
    let at = trimmed(os, &Held { jobs: jobs.clone(), logs: sync_log(1_048_576), ..Held::default() });
    let past = trimmed(os, &Held { jobs, logs: sync_log(1_048_577), ..Held::default() });
    assert_eq!((at, past), (Trim::default(), rotating()), "DESIGN [485] on {os:?}: `logs: {{ maxSize: '1MiB' }}` at 1048576 bytes and one past");
    Ok(())
}

// --- [LOG_REMOVAL]

/// Every file of `logs` this case holds, at one byte each.
fn logs(names: &[&str]) -> BTreeMap<String, u64> { names.iter().map(|name| ((*name).to_owned(), 1)).collect() }

#[rstest]
#[case::a_daemon_no_file_names(Os::Macos, BTreeMap::new(), &["zirbana.tools.local.old.log", "zirbana.tools.local.old.log.1", "zirbana.tools.local.old.log.4"], &[
    "zirbana.tools.local.old.log",
    "zirbana.tools.local.old.log.1",
    "zirbana.tools.local.old.log.4"
])]
// A rotated file alone, whose live file is gone, is the daemon's still.
#[case::a_rotated_file_alone(Os::Macos, BTreeMap::new(), &["zirbana.tools.local.old.log.2"], &["zirbana.tools.local.old.log.2"])]
// Only the four rotated files of decision [236] are a daemon's, and a file of no name under `zirbana.`, as the session process's own, is none.
#[case::files_that_are_no_daemons(Os::Macos, BTreeMap::new(), &["zirbana.tools.local.old.log.5", "zirbana.tools.local.old.log.0", "zirbana.tools.local.old.log.01", "session.log", "notes.txt"], &[])]
#[case::a_daemon_its_property_list_names(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), &["zirbana.tools.local.sync.log", "zirbana.tools.local.sync.log.4"], &[])]
#[case::a_manual_daemon_its_property_list_names(Os::Macos, job(DAEMONS, "zirbana.tools.local.sync.plist", plist("")), &["zirbana.tools.local.sync.log"], &[])]
// A name is the whole of its file's name before the extension, so one it begins with names no other daemon.
#[case::a_name_its_job_only_begins_with(
    Os::Macos,
    job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)),
    &["zirbana.tools.local.sync-old.log", "zirbana.tools.local.syn.log"],
    &["zirbana.tools.local.sync-old.log", "zirbana.tools.local.syn.log"]
)]
#[case::a_daemon_its_unit_names(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", UNIT_HEAD.as_bytes().to_vec()), &["zirbana.tools.local.sync.log"], &[])]
// Any file of the scope's supervisor folders names its daemon (DESIGN [486]), an environment file whose unit a person deleted among them.
#[case::a_daemon_its_environment_file_names(Os::Linux, job("/home/dev/.zirbana/daemons", "zirbana.tools.local.sync.env", b"PATH=/usr/bin\n".to_vec()), &["zirbana.tools.local.sync.log"], &[])]
fn logs_of_a_daemon_no_supervisor_file_names_are_removed(#[case] os: Os, #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] held: &[&str], #[case] removed: &[&str]) {
    let trim = trimmed(os, &Held { jobs, logs: logs(held), ..Held::default() });
    assert_eq!(trim, Trim { removed: set(removed), ..Trim::default() }, "DESIGN [236], [486] on {os:?}: logs {held:?}");
}

// --- [OWN_COPIES]

/// The engine's own copies of these versions under the user `dev`'s home on a Mac, by version (DESIGN [241]).
fn copies(versions: &[&str]) -> BTreeMap<String, PathBuf> { versions.iter().map(|version| ((*version).to_owned(), PathBuf::from(format!("/Users/dev/.zirbana/engine/{version}/zirbana")))).collect() }

/// The timer's property list, which names the copy of this version.
fn timer_naming(version: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    let entries = format!("\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Users/dev/.zirbana/engine/{version}/zirbana</string>\n\t\t<string>tend</string>\n\t</array>\n");
    job(AGENTS, "zirbana.tend.plist", plist(&entries))
}

#[rstest]
#[case::one_copy_no_job_names(&["1.4.2", "1.5.0"], timer_naming("1.5.0"), &["1.4.2"])]
#[case::every_copy_named(&["1.5.0"], timer_naming("1.5.0"), &[])]
#[case::no_job_left(&["1.5.0"], BTreeMap::new(), &["1.5.0"])]
// A version a job names with no copy on the host removes nothing.
#[case::named_with_no_copy(&[], timer_naming("1.5.0"), &[])]
fn own_copy_no_job_names_is_removed(#[case] versions: &[&str], #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] removed: &[&str]) {
    let held = Held { copies: copies(versions), jobs, logs: BTreeMap::new() };
    assert_eq!(trimmed(Os::Macos, &held), Trim { copies: set(removed), ..Trim::default() }, "DESIGN [241], [252]: copies {versions:?}");
}

#[test]
fn trim_rotates_removes_and_keeps_each_file_at_once() {
    let jobs = [timer_naming("1.5.0"), job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), job(DAEMONS, "zirbana.tools.local.idle.plist", plist(MAC_LIMIT))];
    let held = Held {
        copies: copies(&["1.4.2", "1.5.0"]),
        jobs: jobs.into_iter().flatten().collect(),
        logs: [sync_log(1_048_577), logs(&["zirbana.tools.local.idle.log", "zirbana.tools.local.old.log", "zirbana.tools.local.old.log.3", "session.log"])].into_iter().flatten().collect(),
    };
    let want = Trim { copies: set(&["1.4.2"]), rotated: set(&["zirbana.tools.local.sync"]), removed: set(&["zirbana.tools.local.old.log", "zirbana.tools.local.old.log.3"]) };
    assert_eq!(trimmed(Os::Macos, &held), want, "DESIGN [236], [241], [485], [486]: an unnamed copy, a log past its limit, one within it, an unnamed daemon's logs, and the session's");
}
