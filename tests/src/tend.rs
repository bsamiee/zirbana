use core::error::Error;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerSummary, Network, Volume};
use jiff::Timestamp;
use rstest::rstest;
use zirbana_document::Scope;
use zirbana_planner::deadline::Record;
use zirbana_planner::docker::{DEADLINE, ENGINE, LIFETIME, PROBE, PROJECT, RENEW, SESSION, TIME};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{files, prefixed, timer};
use zirbana_planner::tend::{Held, Observed, Sweep, Trim, listed, renewing, swept, trimmed};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Lifetime, Name, Os};

use crate::document::golden;

const NOW: Timestamp = Timestamp::constant(1_795_521_600, 0);

const PREVIOUS: i64 = 1_795_520_700;

const YEAR_AGO: i64 = 1_763_985_600;

fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> { pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect() }

fn container(id: &str, name: &str, pairs: &[(&str, &str)], created: i64) -> ContainerSummary {
    ContainerSummary { id: Some(id.to_owned()), names: Some(vec![format!("/{name}")]), labels: Some(labels(pairs)), created: Some(created), ..ContainerSummary::default() }
}

fn expiring(deadline: &str) -> ContainerSummary {
    container("expiring", "zirbana.tools.local.search", &[(PROJECT, "tools.local"), ("zirbana.name", "container:search"), (LIFETIME, Lifetime::EXPIRING), (DEADLINE, deadline)], YEAR_AGO)
}

fn deadline_file(name: &str, second: i64) -> BTreeMap<String, Record> { BTreeMap::from([(name.to_owned(), Record { deadline: Timestamp::constant(second, 0), received: 4096 })]) }

const HELD: [(&str, &str); 2] = [(SESSION, "tools.local"), (ENGINE, "1.4.2")];

fn session_objects() -> Observed {
    Observed {
        containers: vec![container("fixture", "zirbana.session.postgres", &HELD, YEAR_AGO)],
        networks: vec![Network { id: Some("network-fixture".to_owned()), name: Some("zirbana.session.tools".to_owned()), labels: Some(labels(&HELD)), ..Network::default() }],
        volumes: vec![Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(&HELD), ..Volume::default() }],
        ..Observed::default()
    }
}

fn probe(created: i64) -> ContainerSummary { container("probe", "zirbana-probe-search", &[(PROJECT, PROBE)], created) }

fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|item| (*item).to_owned()).collect() }

fn removing(containers: &[&str]) -> Sweep { Sweep { containers: set(containers), ..Sweep::default() } }

// --- [EXPIRY]

#[rstest]
#[case::label_past_and_no_file(Observed { containers: vec![expiring("2026-11-24T11:59:59Z")], ..Observed::default() }, removing(&["expiring"]))]
#[case::label_at_now_and_no_file(Observed { containers: vec![expiring("2026-11-24T12:00:00Z")], ..Observed::default() }, Sweep::default())]
#[case::label_ahead_and_no_file(Observed { containers: vec![expiring("2026-11-26T12:00:00Z")], ..Observed::default() }, Sweep::default())]
#[case::label_past_and_file_ahead(
    Observed { containers: vec![expiring("2026-11-24T11:00:00Z")], deadlines: deadline_file("zirbana.tools.local.search", 1_795_525_200), ..Observed::default() },
    Sweep::default()
)]
#[case::label_ahead_and_file_past(
    Observed { containers: vec![expiring("2026-11-26T12:00:00Z")], deadlines: deadline_file("zirbana.tools.local.search", 1_795_521_599), ..Observed::default() },
    removing(&["expiring"])
)]
#[case::file_ahead_and_no_label(
    Observed {
        containers: vec![container("expiring", "zirbana.tools.local.search", &[(PROJECT, "tools.local"), (LIFETIME, Lifetime::EXPIRING)], YEAR_AGO)],
        deadlines: deadline_file("zirbana.tools.local.search", 1_795_525_200),
        ..Observed::default()
    },
    Sweep::default()
)]
#[case::label_past_and_a_file_of_another_name(
    Observed { containers: vec![expiring("2026-11-24T11:00:00Z")], deadlines: deadline_file("zirbana.tools.local.other", 1_795_525_200), ..Observed::default() },
    Sweep { containers: set(&["expiring"]), deadlines: set(&["zirbana.tools.local.other"]), ..Sweep::default() }
)]
#[case::nameless_with_its_label_ahead(Observed { containers: vec![ContainerSummary { names: None, ..expiring("2026-11-26T12:00:00Z") }], ..Observed::default() }, Sweep::default())]
#[case::nameless_with_its_label_past(Observed { containers: vec![ContainerSummary { names: None, ..expiring("2026-11-24T11:00:00Z") }], ..Observed::default() }, removing(&["expiring"]))]
#[case::no_label_and_no_file(
    Observed {
        containers: vec![container("expiring", "zirbana.tools.local.search", &[(PROJECT, "tools.local"), (LIFETIME, Lifetime::EXPIRING)], YEAR_AGO)],
        ..Observed::default()
    },
    removing(&["expiring"])
)]
#[case::label_unreadable_and_no_file(Observed { containers: vec![expiring("soon")], ..Observed::default() }, removing(&["expiring"]))]
#[case::stable_with_a_past_deadline_label(
    Observed {
        containers: vec![container("stable", "zirbana.tools.local.search", &[(LIFETIME, "stable"), (DEADLINE, "2026-11-24T11:00:00Z")], YEAR_AGO)],
        ..Observed::default()
    },
    Sweep::default()
)]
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

#[test]
fn expiring_container_past_its_deadline_within_one_second_is_removed() {
    let observed = Observed { containers: vec![expiring("2026-11-24T12:00:00.25Z")], ..Observed::default() };
    assert_eq!(swept(&observed, Timestamp::constant(1_795_521_600, 500_000_000)), removing(&["expiring"]), "DESIGN [252]: now 2026-11-24T12:00:00.5Z");
}

// --- [SESSIONS]

fn session_labelled(pairs: &[(&str, &str)]) -> Observed {
    Observed {
        containers: vec![container("fixture", "zirbana.session.postgres", pairs, YEAR_AGO)],
        networks: vec![Network { id: Some("network-fixture".to_owned()), labels: Some(labels(pairs)), ..Network::default() }],
        volumes: vec![Volume { name: "zirbana.session.postgres".to_owned(), labels: labels(pairs), ..Volume::default() }],
        ..Observed::default()
    }
}

fn of_the_session() -> Sweep { Sweep { containers: set(&["fixture"]), networks: set(&["network-fixture"]), volumes: set(&["zirbana.session.postgres"]), ..Sweep::default() } }

#[rstest]
#[case::socket_unanswered(session_objects(), of_the_session())]
#[case::socket_answered(Observed { answered: set(&["1.4.2"]), ..session_objects() }, Sweep::default())]
#[case::socket_of_another_version_answered(Observed { answered: set(&["1.5.0"]), ..session_objects() }, of_the_session())]
#[case::engine_named_with_no_session_label(session_labelled(&[(PROJECT, "tools.local"), (ENGINE, "1.4.2")]), Sweep::default())]
#[case::session_naming_no_engine(session_labelled(&[(SESSION, "tools.local")]), Sweep::default())]
#[case::two_engines_by_the_socket_of_each(
    Observed {
        containers: vec![
            container("old-engine", "zirbana.session.a", &[(SESSION, "tools.local"), (ENGINE, "1.4.2")], YEAR_AGO),
            container("new-engine", "zirbana.session.b", &[(SESSION, "tools.local"), (ENGINE, "1.5.0")], YEAR_AGO),
        ],
        answered: set(&["1.5.0"]),
        ..Observed::default()
    },
    removing(&["old-engine"])
)]
fn object_of_a_session_whose_socket_does_not_answer_is_removed(#[case] observed: Observed, #[case] want: Sweep) {
    assert_eq!(swept(&observed, NOW), want, "DESIGN [248], [252], [487]: observed {observed:?}");
}

// --- [PROBES]

#[rstest]
#[case::created_a_second_before_the_previous_sweep(Some(PREVIOUS - 1), removing(&["probe"]))]
#[case::created_at_the_previous_sweep(Some(PREVIOUS), Sweep::default())]
#[case::created_a_second_after_the_previous_sweep(Some(PREVIOUS + 1), Sweep::default())]
#[case::created_unknown(None, Sweep::default())]
fn probe_helper_older_than_one_sweep_is_removed(#[case] created: Option<i64>, #[case] want: Sweep) {
    let observed = Observed { containers: vec![ContainerSummary { created, ..probe(0) }], ..Observed::default() };
    assert_eq!(swept(&observed, NOW), want, "DESIGN [223], [252], the plan's 04.9[02]: created {created:?}, now 2026-11-24T12:00:00Z");
}

// --- [DEADLINE_FILES]

#[rstest]
#[case::of_a_listed_expiring_container(vec![expiring("2026-11-26T12:00:00Z")], deadline_file("zirbana.tools.local.search", 1_795_694_400), Sweep::default())]
#[case::of_no_listed_container(vec![], deadline_file("zirbana.tools.local.search", 1_795_694_400), Sweep { deadlines: set(&["zirbana.tools.local.search"]), ..Sweep::default() })]
#[case::of_a_listed_container_that_is_not_expiring(
    vec![container("fixture", "zirbana.tools.local.search", &HELD, YEAR_AGO)],
    deadline_file("zirbana.tools.local.search", 1_795_694_400),
    Sweep { deadlines: set(&["zirbana.tools.local.search"]), ..Sweep::default() }
)]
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

#[test]
fn sweep_lists_docker_by_each_label_it_removes_by() {
    assert_eq!(listed(), ["zirbana.lifetime=expiring", "zirbana.session", "zirbana.project=probe"], "DESIGN [212], [223], [229], [252]");
}

// --- [RENEWAL]

fn renewable(id: &str, pairs: &[(&str, &str)]) -> ContainerSummary {
    let base = [(PROJECT, "tools.local"), (LIFETIME, Lifetime::EXPIRING)];
    container(id, &format!("zirbana.tools.local.{id}"), &[base.as_slice(), pairs].concat(), YEAR_AGO)
}

fn renewed_by_traffic(deadline: &str) -> [(&str, &str); 3] { [(RENEW, "activity"), (TIME, "1h"), (DEADLINE, deadline)] }

const HOUR_BEFORE: i64 = 1_795_518_000;

#[rstest]
#[case::renewed_by_activity(vec![renewable("search", &renewed_by_traffic("2026-11-24T11:00:00Z"))], &[("search", Timestamp::constant(HOUR_BEFORE, 0))])]
#[case::deadline_within_a_second(vec![renewable("search", &renewed_by_traffic("2026-11-24T11:00:00.5Z"))], &[("search", Timestamp::constant(HOUR_BEFORE, 500_000_000))])]
#[case::no_renew_stated(vec![renewable("search", &[(DEADLINE, "2026-11-24T11:00:00Z")])], &[])]
#[case::deadline_unreadable(vec![renewable("search", &renewed_by_traffic("soon"))], &[])]
#[case::deadline_absent(vec![renewable("search", &[(RENEW, "activity"), (TIME, "1h")])], &[])]
#[case::stable(vec![container("stable", "zirbana.tools.local.web", &[(LIFETIME, "stable"), (RENEW, "activity"), (DEADLINE, "2026-11-24T11:00:00Z")], YEAR_AGO)], &[])]
#[case::nameless(vec![ContainerSummary { names: None, ..renewable("search", &renewed_by_traffic("2026-11-24T11:00:00Z")) }], &[])]
#[case::each_of_a_listing(
    vec![
        renewable("search", &renewed_by_traffic("2026-11-24T11:00:00Z")),
        ContainerSummary { names: None, ..renewable("nameless", &renewed_by_traffic("2026-11-24T11:00:00Z")) },
        renewable("idle", &[(DEADLINE, "2026-11-24T11:00:00Z")]),
        renewable("web", &renewed_by_traffic("2026-11-24T12:30:00Z")),
    ],
    &[("search", Timestamp::constant(HOUR_BEFORE, 0)), ("web", Timestamp::constant(HOUR_BEFORE + 5_400, 0))]
)]
fn container_renewed_by_activity_is_renewed_from_its_label(#[case] containers: Vec<ContainerSummary>, #[case] want: &[(&str, Timestamp)]) {
    let renewed = renewing(&containers).map(|(container, name, deadline)| (container.id.clone(), name.to_owned(), deadline)).collect::<Vec<_>>();
    let want = want.iter().map(|(id, deadline)| (Some((*id).to_owned()), format!("zirbana.tools.local.{id}"), *deadline)).collect::<Vec<_>>();
    assert_eq!(renewed, want, "DESIGN [212], [228], [432]: listed {containers:?}");
}

// --- [ROTATION]

const AGENTS: &str = "/Users/dev/Library/LaunchAgents";
const DAEMONS: &str = "/Users/dev/.zirbana/daemons";
const UNITS: &str = "/home/dev/.config/systemd/user";

fn plist(entries: &str) -> Vec<u8> {
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";
    format!("{head}<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>zirbana.tools.local.sync</string>\n{entries}</dict>\n</plist>\n").into_bytes()
}

fn job(folder: &str, name: &str, bytes: Vec<u8>) -> BTreeMap<PathBuf, Vec<u8>> { BTreeMap::from([(PathBuf::from(folder).join(name), bytes)]) }

fn sync_log(length: u64) -> BTreeMap<String, u64> { BTreeMap::from([("zirbana.tools.local.sync.log".to_owned(), length), ("zirbana.tools.local.sync.log.1".to_owned(), 1 << 30)]) }

fn rotating() -> Trim { Trim { rotated: set(&["zirbana.tools.local.sync"]), ..Trim::default() } }

const MAC_LIMIT: &str = "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>1048576</integer>\n";
const UNIT_HEAD: &str = "[Unit]\nStartLimitIntervalSec=0\n\n[Service]\nType=exec\nExecStart=/opt/sync/sync\n";

#[rstest]
#[case::past_its_property_list_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_577, rotating())]
#[case::at_its_property_list_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_576, Trim::default())]
#[case::past_the_limit_of_a_manual_daemon(Os::Macos, job(DAEMONS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), 1_048_577, rotating())]
#[case::a_variable_named_as_the_limit(
    Os::Macos,
    job(AGENTS, "zirbana.tools.local.sync.plist", plist("\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>ZirbanaLogsMaxSize</key>\n\t\t<integer>1</integer>\n\t</dict>\n")),
    1_048_577,
    Trim::default()
)]
#[case::a_limit_written_as_text(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist("\t<key>ZirbanaLogsMaxSize</key>\n\t<string>1</string>\n")), 1_048_577, Trim::default())]
#[case::a_property_list_with_no_limit(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist("")), 1 << 40, Trim::default())]
#[case::past_its_unit_limit(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=1048576\n").into_bytes()), 1_048_577, rotating())]
#[case::at_its_unit_limit(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=1048576\n").into_bytes()), 1_048_576, Trim::default())]
#[case::the_key_in_another_section(
    Os::Linux,
    job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}LogsMaxSize=1\n\n[X-Zirbana]\n\n[X-Other]\nLogsMaxSize=1\n").into_bytes()),
    1_048_577,
    Trim::default()
)]
#[case::a_variable_of_the_environment_file(
    Os::Linux,
    job("/home/dev/.zirbana/daemons", "zirbana.tools.local.sync.env", b"NOTE=\"a\n[X-Zirbana]\nLogsMaxSize=1\n\"\n".to_vec()),
    1_048_577,
    Trim::default()
)]
#[case::the_section_named_twice(
    Os::Linux,
    job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nOther=1\n\n[X-Other]\nLogsMaxSize=1\n\n[X-Zirbana]\nLogsMaxSize=1048576\n").into_bytes()),
    1_048_577,
    rotating()
)]
#[case::the_key_assigned_twice(
    Os::Linux,
    job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=1\nLogsMaxSize=1048576\n").into_bytes()),
    1_048_576,
    Trim::default()
)]
#[case::a_property_list_limit_of_zero(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist("\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>0</integer>\n")), 2, Trim::default())]
#[case::a_unit_limit_of_zero(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", format!("{UNIT_HEAD}\n[X-Zirbana]\nLogsMaxSize=0\n").into_bytes()), 2, Trim::default())]
fn log_past_the_limit_its_supervisor_file_holds_is_rotated(#[case] os: Os, #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] length: u64, #[case] want: Trim) {
    let held = Held { jobs, logs: sync_log(length), ..Held::default() };
    assert_eq!(trimmed(os, &held), want, "DESIGN [236], [485]: a log of {length} bytes on {os:?} beside {:?}", held.jobs.keys().collect::<Vec<_>>());
}

#[rstest]
fn log_past_the_limit_its_rendered_file_states_is_rotated(#[values((Os::Macos, "/Users/dev"), (Os::Linux, "/home/dev"))] host: (Os, &str)) -> Result<(), Box<dyn Error>> {
    let (os, home) = host;
    let document = golden(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB"}}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, os).map_err(|refusals| refusals.first().clone())?;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let jobs = daemons.iter().map(|daemon| files(os, &prefix, daemon, home.as_ref())).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let at = trimmed(os, &Held { jobs: jobs.clone(), logs: sync_log(1_048_576), ..Held::default() });
    let past = trimmed(os, &Held { jobs, logs: sync_log(1_048_577), ..Held::default() });
    assert_eq!((at, past), (Trim::default(), rotating()), "DESIGN [485] on {os:?}: `logs: {{ maxSize: '1MiB' }}` at 1048576 bytes and one past");
    Ok(())
}

// --- [LOG_REMOVAL]

fn logs(names: &[&str]) -> BTreeMap<String, u64> { names.iter().map(|name| ((*name).to_owned(), 1)).collect() }

#[rstest]
#[case::a_daemon_no_file_names(
    Os::Macos,
    BTreeMap::new(),
    &["zirbana.tools.local.old.log", "zirbana.tools.local.old.log.1", "zirbana.tools.local.old.log.3", "zirbana.tools.local.old.log.4"],
    &["zirbana.tools.local.old.log", "zirbana.tools.local.old.log.1", "zirbana.tools.local.old.log.3", "zirbana.tools.local.old.log.4"]
)]
#[case::a_rotated_file_alone(Os::Macos, BTreeMap::new(), &["zirbana.tools.local.old.log.2"], &["zirbana.tools.local.old.log.2"])]
#[case::files_that_are_no_daemons(
    Os::Macos,
    BTreeMap::new(),
    &["zirbana.tools.local.old.log.5", "zirbana.tools.local.old.log.0", "zirbana.tools.local.old.log.01", "session.log", "notes.txt", "zirbana.log", "zirbana-other.log"],
    &[]
)]
#[case::a_daemon_its_property_list_names(Os::Macos, job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)), &["zirbana.tools.local.sync.log", "zirbana.tools.local.sync.log.4"], &[])]
#[case::a_manual_daemon_its_property_list_names(Os::Macos, job(DAEMONS, "zirbana.tools.local.sync.plist", plist("")), &["zirbana.tools.local.sync.log"], &[])]
#[case::a_name_its_job_only_begins_with(
    Os::Macos,
    job(AGENTS, "zirbana.tools.local.sync.plist", plist(MAC_LIMIT)),
    &["zirbana.tools.local.sync-old.log", "zirbana.tools.local.syn.log"],
    &["zirbana.tools.local.sync-old.log", "zirbana.tools.local.syn.log"]
)]
#[case::a_daemon_its_unit_names(Os::Linux, job(UNITS, "zirbana.tools.local.sync.service", UNIT_HEAD.as_bytes().to_vec()), &["zirbana.tools.local.sync.log"], &[])]
#[case::a_daemon_its_environment_file_names(Os::Linux, job("/home/dev/.zirbana/daemons", "zirbana.tools.local.sync.env", b"PATH=/usr/bin\n".to_vec()), &["zirbana.tools.local.sync.log"], &[])]
fn logs_of_a_daemon_no_supervisor_file_names_are_removed(#[case] os: Os, #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] held: &[&str], #[case] removed: &[&str]) {
    let trim = trimmed(os, &Held { jobs, logs: logs(held), ..Held::default() });
    assert_eq!(trim, Trim { removed: set(removed), ..Trim::default() }, "DESIGN [236], [486] on {os:?}: logs {held:?}");
}

// --- [OWN_COPIES]

fn copies(versions: &[&str]) -> BTreeMap<String, PathBuf> { versions.iter().map(|version| ((*version).to_owned(), PathBuf::from(format!("/Users/dev/.zirbana/engine/{version}/zirbana")))).collect() }

fn timer_naming(version: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    let entries = format!("\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Users/dev/.zirbana/engine/{version}/zirbana</string>\n\t\t<string>tend</string>\n\t</array>\n");
    job(AGENTS, "zirbana.tend.plist", plist(&entries))
}

#[rstest]
#[case::one_copy_no_job_names(&["1.4.2", "1.5.0"], timer_naming("1.5.0"), &["1.4.2"])]
#[case::every_copy_named(&["1.5.0"], timer_naming("1.5.0"), &[])]
#[case::no_job_left(&["1.5.0"], BTreeMap::new(), &["1.5.0"])]
#[case::named_with_no_copy(&[], timer_naming("1.5.0"), &[])]
fn own_copy_no_job_names_is_removed(#[case] versions: &[&str], #[case] jobs: BTreeMap<PathBuf, Vec<u8>>, #[case] removed: &[&str]) {
    let held = Held { copies: copies(versions), jobs, logs: BTreeMap::new() };
    assert_eq!(trimmed(Os::Macos, &held), Trim { copies: set(removed), ..Trim::default() }, "DESIGN [241], [252]: copies {versions:?}");
}

#[rstest]
#[case::plain_home_on_a_mac(Os::Macos, "/Users/dev")]
#[case::home_holding_markup_on_a_mac(Os::Macos, "/Users/a&b<c>")]
#[case::plain_home_on_linux(Os::Linux, "/home/dev")]
#[case::home_needing_quotes_on_linux(Os::Linux, "/home/d $v%1 \"x\"")]
fn own_copy_the_timer_runs_stays(#[case] os: Os, #[case] home: &str) -> Result<(), Box<dyn Error>> {
    let home = Path::new(home);
    let copies = ["1.4.2", "1.5.0"].map(|version| (version.to_owned(), kept(Scope::User, home, Own::Engine { version })));
    let held = Held { copies: copies.into(), jobs: timer(os, Scope::User, home, "1.5.0")?, logs: BTreeMap::new() };
    assert_eq!(trimmed(os, &held), Trim { copies: set(&["1.4.2"]), ..Trim::default() }, "DESIGN [241] on {os:?} under {}", home.display());
    Ok(())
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
