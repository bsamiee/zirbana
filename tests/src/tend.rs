use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerSummary, ContainerSummaryStateEnum, Network, Volume};
use jiff::Timestamp;
use rstest::rstest;
use zirbana_docker::{Label, Record, Sweep, SweepObservation, renewing, swept};
use zirbana_document::{DocumentError, Name, Os, Refusal};
use zirbana_plan::{EngineHome, Resources, resolved};
use zirbana_supervisor::{Entry, Held, SupervisorError, Trim, files, housekeeping, prefixed, timer, trimmed};

use crate::document::decode;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

// --- [CONSTANTS] -----------------------------------------------------------------------

const NOW: Timestamp = Timestamp::constant(1_795_521_600, 0);

const YEAR_AGO: i64 = 1_763_985_600;

const LIMIT: &str = "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>1048576</integer>\n";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Plan(#[from] SupervisorError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn labels(pairs: &[(Label, &str)]) -> HashMap<String, String> { pairs.iter().map(|(label, value)| (label.to_string(), (*value).to_owned())).collect() }

fn container(id: &str, pairs: &[(Label, &str)], created: Option<i64>) -> ContainerSummary {
    ContainerSummary { id: Some(id.to_owned()), names: Some(vec![format!("/zirbana.tools.local.{id}")]), labels: Some(labels(pairs)), created, ..ContainerSummary::default() }
}

fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|item| (*item).to_owned()).collect() }

fn rotated(names: &[&str]) -> BTreeMap<String, u32> { names.iter().map(|name| ((*name).to_owned(), 4)).collect() }

fn sized(logs: &[(&str, u64)]) -> BTreeMap<String, u64> { logs.iter().map(|(file, length)| ((*file).to_owned(), *length)).collect() }

fn plist(entries: &str) -> Vec<u8> {
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";
    format!("{head}<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>zirbana.tools.local.sync</string>\n{entries}</dict>\n</plist>\n").into_bytes()
}

fn unit(sections: &str) -> Vec<u8> { format!("[Unit]\nStartLimitIntervalSec=0\n\n[Service]\nType=exec\nExecStart=/opt/sync/sync\n{sections}").into_bytes() }

// --- [SWEEP]

#[test]
fn expiring_container_past_the_deadline_in_force_goes_with_every_file_no_staying_one_holds() -> Outcome {
    let expiring = |id: &str, deadline: &str| container(id, &[(Label::Lifetime, "expiring"), (Label::Deadline, deadline)], Some(YEAR_AGO));
    let record = |deadline: &str| -> Result<Record, jiff::Error> { Ok(Record { deadline: deadline.parse()?, received: 4096 }) };
    let observed = SweepObservation {
        containers: vec![
            expiring("past-by-a-nanosecond", "2026-11-24T11:59:59.999999999Z"),
            expiring("at-now", "2026-11-24T12:00:00Z"),
            expiring("file-ahead", "2026-11-24T11:00:00Z"),
            expiring("file-past", "2026-11-25T12:00:00Z"),
            expiring("filed-by-name", "2026-11-24T11:00:00Z"),
            expiring("unreadable", "soon"),
            container("unlabelled", &[(Label::Lifetime, "expiring")], Some(YEAR_AGO)),
            container("stable", &[(Label::Lifetime, "stable"), (Label::Deadline, "2026-11-24T11:00:00Z")], Some(YEAR_AGO)),
        ],
        deadlines: BTreeMap::from([
            ("file-ahead".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("file-past".to_owned(), record("2026-11-24T11:59:59Z")?),
            ("zirbana.tools.local.filed-by-name".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("stable".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("gone".to_owned(), record("2026-11-24T13:00:00Z")?),
        ]),
        ..SweepObservation::default()
    };
    let want = Sweep {
        containers: set(&["past-by-a-nanosecond", "file-past", "filed-by-name", "unreadable", "unlabelled"]),
        deadlines: set(&["file-past", "zirbana.tools.local.filed-by-name", "stable", "gone"]),
        ..Sweep::default()
    };
    assert_eq!(swept(&observed, NOW), want, "now 2026-11-24T12:00:00Z, files keyed by container ID, observed {observed:?}");
    Ok(())
}

#[test]
fn session_object_goes_once_the_socket_of_its_engine_does_not_answer() {
    let held = |engine: &str| labels(&[(Label::Session, "tools.local"), (Label::Engine, engine)]);
    let network = |id: &str, marks: HashMap<String, String>| Network { id: Some(id.to_owned()), labels: Some(marks), ..Network::default() };
    let volume = |name: &str, marks: HashMap<String, String>| Volume { name: name.to_owned(), labels: marks, ..Volume::default() };
    let unowned = labels(&[(Label::Session, "tools.local")]);
    let observed = SweepObservation {
        containers: vec![
            container("unanswered", &[(Label::Session, "tools.local"), (Label::Engine, "1.4.2")], Some(YEAR_AGO)),
            container("answered", &[(Label::Session, "tools.local"), (Label::Engine, "1.5.0")], Some(YEAR_AGO)),
            container("unowned", &[(Label::Session, "tools.local")], Some(YEAR_AGO)),
        ],
        networks: vec![network("unanswered", held("1.4.2")), network("answered", held("1.5.0")), network("unowned", unowned.clone())],
        volumes: vec![volume("unanswered", held("1.4.2")), volume("answered", held("1.5.0")), volume("unowned", unowned)],
        answered: set(&["1.5.0"]),
        ..SweepObservation::default()
    };
    let want = Sweep { containers: set(&["unanswered"]), networks: set(&["unanswered"]), volumes: set(&["unanswered"]), ..Sweep::default() };
    assert_eq!(swept(&observed, NOW), want, "the socket of 1.5.0 answers and that of 1.4.2 does not");
}

#[test]
fn helper_goes_once_it_no_longer_runs_and_was_made_before_the_previous_sweep() {
    const PREVIOUS: i64 = 1_795_520_700;
    let helper = |id: &str, state: Option<ContainerSummaryStateEnum>, created: Option<i64>| ContainerSummary { state, ..container(id, &[(Label::Project, "helper")], created) };
    let observed = SweepObservation {
        containers: vec![
            helper("exited-before", Some(ContainerSummaryStateEnum::EXITED), Some(PREVIOUS - 1)),
            helper("exited-at", Some(ContainerSummaryStateEnum::EXITED), Some(PREVIOUS)),
            helper("created-before", Some(ContainerSummaryStateEnum::CREATED), Some(PREVIOUS - 1)),
            helper("dead-before", Some(ContainerSummaryStateEnum::DEAD), Some(PREVIOUS - 1)),
            helper("running-a-year", Some(ContainerSummaryStateEnum::RUNNING), Some(YEAR_AGO)),
            helper("restarting-a-year", Some(ContainerSummaryStateEnum::RESTARTING), Some(YEAR_AGO)),
            helper("undated", Some(ContainerSummaryStateEnum::EXITED), None),
            helper("stateless", None, Some(YEAR_AGO)),
            ContainerSummary { state: Some(ContainerSummaryStateEnum::EXITED), ..container("exited-not-a-helper", &[], Some(YEAR_AGO)) },
        ],
        ..SweepObservation::default()
    };
    let want = Sweep { containers: set(&["exited-before", "created-before", "dead-before"]), ..Sweep::default() };
    assert_eq!(swept(&observed, NOW), want, "now 2026-11-24T12:00:00Z, the previous sweep 15 minutes earlier");
}

// --- [RENEWAL]

#[test]
fn renewal_reads_the_traffic_of_each_expiring_container_renewed_by_activity_with_a_time() {
    let expiring = |id: &str, pairs: &[(Label, &str)]| container(id, &[[(Label::Lifetime, "expiring"), (Label::Deadline, "2026-11-24T11:00:00Z")].as_slice(), pairs].concat(), Some(YEAR_AGO));
    let containers = [
        expiring("renewed", &[(Label::Renew, "activity"), (Label::Time, "1h")]),
        expiring("untimed", &[(Label::Renew, "activity")]),
        expiring("renewed-by-none", &[(Label::Renew, "none"), (Label::Time, "1h")]),
        expiring("unrenewed", &[(Label::Time, "1h")]),
        container("stable", &[(Label::Lifetime, "stable"), (Label::Renew, "activity"), (Label::Time, "1h")], Some(YEAR_AGO)),
    ];
    let read = renewing(&containers).map(|(_, id)| id).collect::<Vec<_>>();
    assert_eq!(read, ["renewed"], "by the ID of each, listed {containers:?}");
}

// --- [TRIM]

#[test]
fn log_past_the_limit_of_its_property_list_is_rotated() {
    let held = Held {
        jobs: BTreeMap::from([
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.past.plist"), plist(LIMIT)),
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.at.plist"), plist(LIMIT)),
            (PathBuf::from("/Users/dev/.zirbana/daemons/zirbana.tools.local.manual.plist"), plist(LIMIT)),
            (
                PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.variable.plist"),
                plist("\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>ZirbanaLogsMaxSize</key>\n\t\t<integer>1</integer>\n\t</dict>\n"),
            ),
        ]),
        logs: sized(&[
            ("zirbana.tools.local.past.log", 1_048_577),
            ("zirbana.tools.local.at.log", 1_048_576),
            ("zirbana.tools.local.manual.log", 1_048_577),
            ("zirbana.tools.local.variable.log", 1_048_577),
        ]),
        ..Held::default()
    };
    let want = Trim { rotated: rotated(&["zirbana.tools.local.past", "zirbana.tools.local.manual"]), ..Trim::default() };
    assert_eq!(trimmed(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held, NOW), want, "a limit of 1048576 bytes in an agent's list and a manual job's, held {held:?}");
}

#[test]
fn log_past_the_limit_of_its_unit_is_rotated() {
    let folder = Path::new("/home/dev/.config/systemd/user");
    let held = Held {
        jobs: BTreeMap::from([
            (folder.join("zirbana.tools.local.past.service"), unit("\n[X-Zirbana]\nLogsMaxSize=1048576\n")),
            (folder.join("zirbana.tools.local.at.service"), unit("\n[X-Zirbana]\nLogsMaxSize=1048576\n")),
            (folder.join("zirbana.tools.local.repeated.service"), unit("\n[X-Zirbana]\nOther=1\n\n[X-Other]\nLogsMaxSize=1\n\n[X-Zirbana]\nLogsMaxSize=1048576\n")),
            (folder.join("zirbana.tools.local.zeroed.service"), unit("\n[X-Zirbana]\nLogsMaxSize=1048576\nLogsMaxSize=0\n")),
        ]),
        logs: sized(&[
            ("zirbana.tools.local.past.log", 1_048_577),
            ("zirbana.tools.local.at.log", 1_048_576),
            ("zirbana.tools.local.repeated.log", 1_048_577),
            ("zirbana.tools.local.zeroed.log", 1_048_577),
        ]),
        ..Held::default()
    };
    let want = Trim { rotated: rotated(&["zirbana.tools.local.past", "zirbana.tools.local.repeated"]), ..Trim::default() };
    assert_eq!(trimmed(Os::Linux, EngineHome::User(Path::new("/home/dev")), &held, NOW), want, "the last `LogsMaxSize` of every `[X-Zirbana]` section, held {held:?}");
}

#[rstest]
fn log_past_the_limit_its_rendered_file_states_is_rotated(#[values((Os::Macos, "/Users/dev"), (Os::Linux, "/home/dev"))] host: (Os, &str)) -> Outcome {
    let (os, home) = host;
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB"}}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, os).map_err(SupervisorError::Refused)?;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let rendered = daemons.iter().map(|daemon| files(os, &prefix, daemon, home.as_ref())).collect::<Result<Vec<_>, _>>()?;
    let jobs = rendered.into_iter().flatten().map(|(path, file)| (path, file.bytes)).collect::<BTreeMap<_, _>>();
    let at = trimmed(os, EngineHome::User(home.as_ref()), &Held { jobs: jobs.clone(), logs: sized(&[("zirbana.tools.local.sync.log", 1_048_576)]), ..Held::default() }, NOW);
    let past = trimmed(os, EngineHome::User(home.as_ref()), &Held { jobs, logs: sized(&[("zirbana.tools.local.sync.log", 1_048_577)]), ..Held::default() }, NOW);
    let rotating = Trim { rotated: rotated(&["zirbana.tools.local.sync"]), ..Trim::default() };
    assert_eq!((at, past), (Trim::default(), rotating), "on {os:?}: `logs: {{ maxSize: '1MiB' }}` at 1048576 bytes and one past");
    Ok(())
}

#[test]
fn logs_of_a_daemon_no_property_list_names_are_removed() {
    let held = Held {
        jobs: BTreeMap::from([
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"), plist(LIMIT)),
            (PathBuf::from("/Users/dev/.zirbana/daemons/zirbana.tools.local.manual.plist"), plist("")),
        ]),
        logs: sized(&[
            ("zirbana.tools.local.sync.log", 1),
            ("zirbana.tools.local.sync.log.4", 1),
            ("zirbana.tools.local.manual.log", 1),
            ("zirbana.tools.local.sync-old.log", 1),
            ("zirbana.tools.local.old.log", 1),
            ("zirbana.tools.local.old.log.1", 1),
            ("zirbana.tools.local.old.log.4", 1),
            ("zirbana.tools.local.gone.log.2", 1),
            ("zirbana.tools.local.old.log.5", 1),
            ("zirbana.tools.local.old.log.0", 1),
            ("zirbana.tools.local.old.log.01", 1),
            ("session.log", 1),
            ("zirbana.log", 1),
            ("zirbana-other.log", 1),
        ]),
        ..Held::default()
    };
    let removed = set(&[
        "zirbana.tools.local.sync-old.log",
        "zirbana.tools.local.old.log",
        "zirbana.tools.local.old.log.1",
        "zirbana.tools.local.old.log.4",
        "zirbana.tools.local.old.log.5",
        "zirbana.tools.local.gone.log.2",
    ]);
    assert_eq!(trimmed(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held, NOW), Trim { removed, ..Trim::default() }, "an agent's and a manual job's logs stay, held {held:?}");
}

#[test]
fn logs_of_a_daemon_no_unit_names_are_removed_whatever_its_variables_file() {
    let held = Held {
        jobs: BTreeMap::from([
            (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tools.local.sync.service"), unit("")),
            (PathBuf::from("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"), b"PATH=/usr/bin\n".to_vec()),
            (PathBuf::from("/home/dev/.zirbana/daemons/zirbana.tools.local.orphan.env"), b"PATH=/usr/bin\n".to_vec()),
        ]),
        logs: sized(&[("zirbana.tools.local.sync.log", 1), ("zirbana.tools.local.orphan.log", 1), ("zirbana.tools.local.orphan.log.3", 1)]),
        ..Held::default()
    };
    let removed = set(&["zirbana.tools.local.orphan.log", "zirbana.tools.local.orphan.log.3"]);
    assert_eq!(trimmed(Os::Linux, EngineHome::User(Path::new("/home/dev")), &held, NOW), Trim { removed, ..Trim::default() }, "a variables file alone names no daemon, held {held:?}");
}

#[rstest]
#[case::home_holding_markup_on_a_mac(Os::Macos, "/Users/a&b<c>")]
#[case::home_needing_quotes_on_linux(Os::Linux, "/home/d $v%1")]
fn own_copy_the_timer_runs_stays_and_every_other_goes(#[case] os: Os, #[case] home: &str) -> Outcome {
    let home = Path::new(home);
    let copies = ["1.4.2", env!("CARGO_PKG_VERSION")].map(|version| (version.to_owned(), home.join(format!(".zirbana/engine/{version}/zirbana"))));
    let held = Held { copies: copies.into(), jobs: timer(os, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(), ..Held::default() };
    assert_eq!(trimmed(os, EngineHome::User(home), &held, NOW), Trim { copies: set(&["1.4.2"]), ..Trim::default() }, "on {os:?} under {}", home.display());
    Ok(())
}

#[test]
fn own_timer_log_past_the_default_limit_is_rotated_and_kept_while_its_list_names_it() -> Outcome {
    let home = Path::new("/Users/dev");
    let name = housekeeping(EngineHome::User(home));
    let held = Held {
        jobs: timer(Os::Macos, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(),
        logs: sized(&[(format!("{name}.log").as_str(), 50_000_001), (format!("{name}.log.1").as_str(), 1)]),
        ..Held::default()
    };
    assert_eq!(
        trimmed(Os::Macos, EngineHome::User(home), &held, NOW),
        Trim { rotated: BTreeMap::from([(name, 4)]), ..Trim::default() },
        "a timer's log one byte past the 50 MB a daemon's logs default to"
    );
    Ok(())
}

#[test]
fn snapshot_repository_whose_walked_folder_is_gone_is_removed_and_a_staging_one_goes_once_older_than_the_previous_sweep() {
    const PREVIOUS: i64 = 1_795_520_700;
    let staged = |seconds: i64| Entry::Staging { modified: Timestamp::constant(seconds, 0) };
    let snapshots = BTreeMap::from([
        ("5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081".to_owned(), Entry::Standing),
        ("a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f70815f1d3c9a2b7e4f60".to_owned(), Entry::Gone),
        (".tmpLeft".to_owned(), staged(PREVIOUS - 1)),
        (".tmpAtThePreviousSweep".to_owned(), staged(PREVIOUS)),
        (".tmpBuilding".to_owned(), staged(PREVIOUS + 600)),
    ]);
    let held = Held { snapshots, ..Held::default() };
    let gone = set(&["a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f70815f1d3c9a2b7e4f60", ".tmpLeft"]);
    assert_eq!(
        trimmed(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held, NOW),
        Trim { snapshots: gone, ..Trim::default() },
        "now 2026-11-24T12:00:00Z, the previous sweep 15 minutes earlier, held {held:?}"
    );
}
