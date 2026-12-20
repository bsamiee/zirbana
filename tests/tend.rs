mod session;

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerSummary, ContainerSummaryStateEnum, Network, Volume};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use zirbana_docker::deadline::Record;
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Label, SessionHome};
use zirbana_docker::sweep::{SessionObjects, Sweep, SweepObservation, renewing, swept};
use zirbana_document::error::{DocumentError, Refusal};
use zirbana_document::host::Os;
use zirbana_document::names::Name;
use zirbana_image::snapshot::Entry;
use zirbana_plan::folder::EngineHome;
use zirbana_plan::resources::{Resources, resolved};
use zirbana_supervisor::error::SupervisorError;
use zirbana_supervisor::housekeeping::{Held, Trim, housekeeping, plan_trim, timer};
use zirbana_supervisor::jobs::{files, prefixed};

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

const NOW: Timestamp = Timestamp::constant(1_795_521_600, 0);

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

fn container(id: &str, pairs: &[(Label, &str)]) -> ContainerSummary { ContainerSummary { id: Some(id.to_owned()), labels: Some(labels(pairs)), ..ContainerSummary::default() } }

fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|&item| item.to_owned()).collect() }

fn truncated(names: &[&str]) -> BTreeMap<String, BTreeSet<NonZero<u32>>> { names.iter().map(|&name| (name.to_owned(), BTreeSet::new())).collect() }

fn sized(logs: &[(&str, u64)]) -> BTreeMap<String, u64> { logs.iter().map(|&(file, length)| (file.to_owned(), length)).collect() }

fn plist(label: &str, entries: &str) -> Vec<u8> {
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";
    format!("{head}<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n{entries}</dict>\n</plist>\n").into_bytes()
}

// --- [SWEEP]

#[test]
fn expiration_uses_the_record_in_force_and_preserves_the_evidence_for_removal() -> Result<(), Failure> {
    let [original, revised] = ["0123456789abcdef", "fedcba9876543210"].map(|bytes| bytes.repeat(4));
    let expiring = |id: &str, deadline: &str, generation: &str| container(id, &[(Label::Lifetime, "expiring"), (Label::Deadline, deadline), (Label::Expiry, generation)]);
    let record = |deadline: &str| -> Result<Record, jiff::Error> { Ok(Record { deadline: deadline.parse()?, accepted: 4 }) };
    let observed = SweepObservation {
        containers: vec![
            expiring("past-by-a-nanosecond", "2026-11-24T11:59:59.999999999Z", &original),
            expiring("at-now", "2026-11-24T12:00:00Z", &original),
            expiring("file-ahead", "2026-11-24T11:00:00Z", &original),
            expiring("file-past", "2026-11-25T12:00:00Z", &revised),
            expiring("filed-by-name", "2026-11-24T11:00:00Z", &original),
            expiring("file-unreadable", "2026-11-24T11:00:00Z", &original),
            expiring("unreadable", "soon", &revised),
            container("legacy", &[(Label::Lifetime, "expiring"), (Label::Deadline, "2026-11-24T11:00:00Z")]),
            container("missing-deadline", &[(Label::Lifetime, "expiring")]),
            container("stable", &[(Label::Lifetime, "stable"), (Label::Deadline, "2026-11-24T11:00:00Z")]),
        ],
        deadlines: BTreeMap::from([
            ("file-ahead".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("file-past".to_owned(), record("2026-11-24T11:59:59Z")?),
            ("zirbana.tools.local.filed-by-name".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("stable".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("gone".to_owned(), record("2026-11-24T13:00:00Z")?),
        ]),
        unread_deadlines: set(&["file-unreadable"]),
        ..SweepObservation::default()
    };
    let Sweep { containers, deadlines, sessions, expirations } = swept(&observed, NOW);
    assert_eq!(containers, set(&["past-by-a-nanosecond", "file-past", "filed-by-name", "legacy"]), "expiration uses the effective deadline for each Docker ID, including older objects");
    assert_eq!(deadlines, set(&["file-past", "zirbana.tools.local.filed-by-name", "stable", "gone"]), "held expiring IDs keep their readable records");
    let evidence = expirations.into_iter().map(|(id, (expiry, instant))| (id, (expiry.to_string(), instant))).collect::<BTreeMap<_, _>>();
    let expected = BTreeMap::from([
        ("past-by-a-nanosecond".to_owned(), (original.clone(), "2026-11-24T11:59:59.999999999Z".parse()?)),
        ("file-past".to_owned(), (revised, "2026-11-24T11:59:59Z".parse()?)),
        ("filed-by-name".to_owned(), (original, "2026-11-24T11:00:00Z".parse()?)),
    ]);
    assert_eq!(evidence, expected, "removal must carry the observed generation and effective deadline for each expired container");
    assert!(sessions.is_empty(), "these containers have no session owner: {sessions:?}");
    Ok(())
}

#[test]
fn session_sweep_groups_abandoned_objects_by_home_and_engine() -> Result<(), DockerError> {
    let home = tempfile::TempDir::new()?;
    let foreign = tempfile::TempDir::new()?;
    let home = SessionHome::new(EngineHome::User(home.path()))?;
    let foreign = SessionHome::new(EngineHome::User(foreign.path()))?.to_string();
    let scope = home.to_string();
    let held = |engine: &str, scope: &str| labels(&[(Label::Session, "tools.local"), (Label::Engine, engine), (Label::Home, scope)]);
    let groups = [
        ("abandoned", held("1.4.2", &scope)),
        ("active", held("1.5.0", &scope)),
        ("foreign", held("1.4.2", &foreign).into_iter().chain(labels(&[(Label::Lifetime, "expiring"), (Label::Deadline, "2026-11-24T11:00:00Z")])).collect()),
        ("broken-engine", held("../../other", &scope)),
        ("unowned", labels(&[(Label::Session, "tools.local"), (Label::Home, &scope)])),
        ("durable", labels(&[(Label::Engine, "1.4.2"), (Label::Home, &scope)])),
    ];
    let observed = SweepObservation {
        containers: groups.iter().map(|(id, marks)| ContainerSummary { id: Some(format!("{id}-container")), labels: Some(marks.clone()), ..ContainerSummary::default() }).collect(),
        networks: groups.iter().map(|(id, marks)| Network { id: Some(format!("{id}-network")), labels: Some(marks.clone()), ..Network::default() }).collect(),
        volumes: groups.into_iter().map(|(id, marks)| Volume { name: format!("{id}-volume"), labels: marks, ..Volume::default() }).collect(),
        answered: set(&["1.5.0"]),
        sockets: set(&["1.5.0", "1.6.0"]),
        home: Some(home),
        ..SweepObservation::default()
    };
    let objects = SessionObjects { containers: set(&["abandoned-container"]), networks: set(&["abandoned-network"]), volumes: set(&["abandoned-volume"]) };
    let expected = Sweep { sessions: BTreeMap::from([("1.4.2".to_owned(), objects), ("1.6.0".to_owned(), SessionObjects::default())]), ..Sweep::default() };
    assert_eq!(swept(&observed, NOW), expected, "abandoned 1.4.2 objects and the stale 1.6.0 socket can be reaped independently");
    Ok(())
}

#[test]
fn sweeps_reap_only_inactive_helpers_older_than_one_interval() {
    let previous = NOW.as_second() - 15 * 60;
    let helper = |id: &str, state: Option<ContainerSummaryStateEnum>, created: Option<i64>| ContainerSummary { state, created, ..container(id, &[(Label::Project, "helper")]) };
    let observed = SweepObservation {
        containers: vec![
            helper("exited-before", Some(ContainerSummaryStateEnum::EXITED), Some(previous - 1)),
            helper("exited-at", Some(ContainerSummaryStateEnum::EXITED), Some(previous)),
            helper("created-before", Some(ContainerSummaryStateEnum::CREATED), Some(previous - 1)),
            helper("stopped-before", Some(ContainerSummaryStateEnum::STOPPED), Some(previous - 1)),
            helper("dead-before", Some(ContainerSummaryStateEnum::DEAD), Some(previous - 1)),
            helper("running", Some(ContainerSummaryStateEnum::RUNNING), Some(previous - 1)),
            helper("restarting", Some(ContainerSummaryStateEnum::RESTARTING), Some(previous - 1)),
            helper("undated", Some(ContainerSummaryStateEnum::EXITED), None),
            helper("stateless", None, Some(previous - 1)),
            ContainerSummary { state: Some(ContainerSummaryStateEnum::EXITED), created: Some(previous - 1), ..container("exited-app", &[]) },
        ],
        ..SweepObservation::default()
    };
    let want = Sweep { containers: set(&["exited-before", "created-before", "stopped-before", "dead-before"]), ..Sweep::default() };
    assert_eq!(swept(&observed, NOW), want, "now 2026-11-24T12:00:00Z, the previous sweep 15 minutes earlier");
}

// --- [RENEWAL]

#[test]
fn only_identified_activity_renewals_request_traffic_evidence() {
    let expiring = |id: &str, renew, time| container(id, &[(Label::Lifetime, "expiring"), (Label::Renew, renew), (Label::Time, time)]);
    let containers = [
        expiring("renewable", "activity", "1h"),
        ContainerSummary { id: None, ..expiring("unidentified", "activity", "1h") },
        container("untimed", &[(Label::Lifetime, "expiring"), (Label::Renew, "activity")]),
        container("unrenewed", &[(Label::Lifetime, "expiring"), (Label::Time, "1h")]),
        expiring("unrecognized", "manual", "1h"),
        container("stable", &[(Label::Lifetime, "stable"), (Label::Renew, "activity"), (Label::Time, "1h")]),
    ];
    let read = renewing(&containers).map(|(_, id)| id).collect::<Vec<_>>();
    assert_eq!(read, ["renewable"], "traffic is sampled by Docker ID, even when the initial deadline label is absent");
}

// --- [TRIM]

#[test]
fn launchd_rotates_above_the_top_level_limit_for_installed_and_manual_jobs() {
    let held = Held {
        jobs: BTreeMap::from([
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.past.plist"), plist("zirbana.tools.local.past", LIMIT)),
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.at.plist"), plist("zirbana.tools.local.at", LIMIT)),
            (PathBuf::from("/Users/dev/.zirbana/daemons/zirbana.tools.local.manual.plist"), plist("zirbana.tools.local.manual", LIMIT)),
            (
                PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.variable.plist"),
                plist("zirbana.tools.local.variable", "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>ZirbanaLogsMaxSize</key>\n\t\t<string>1</string>\n\t</dict>\n"),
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
    let want = Trim { rotated: truncated(&["zirbana.tools.local.past", "zirbana.tools.local.manual"]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held), want, "a limit of 1048576 bytes in an agent's list and a manual job's, held {held:?}");
}

#[test]
fn sparse_log_rotation_moves_existing_generations_without_overflow() {
    let name = "zirbana.tools.local.sync";
    let list = plist(name, &format!("{LIMIT}\t<key>ZirbanaLogsMaxFiles</key>\n\t<integer>{}</integer>\n", u32::MAX));
    let excess = format!("{name}.log.{}", u32::MAX);
    let held = Held {
        jobs: BTreeMap::from([(PathBuf::from("/Users/dev/Library/LaunchAgents").join(format!("{name}.plist")), list)]),
        logs: sized(&[(&format!("{name}.log"), 1_048_577), (&format!("{name}.log.2"), 1), (&excess, 1)]),
        ..Held::default()
    };
    let rotated = BTreeMap::from([(name.to_owned(), [1, 3].into_iter().filter_map(NonZero::new).collect())]);
    let want = Trim { rotated, removed: set(&[&excess]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held), want, "only the live log and copy 2 have a destination, held {held:?}");
}

#[test]
fn declared_log_policy_survives_rendering_for_launchd() -> Result<(), Failure> {
    let (os, home) = (Os::Macos, "/Users/dev");
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB","maxFiles":3}}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, os).map_err(SupervisorError::Refused)?;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let jobs = itertools::process_results(daemons.iter().map(|daemon| files(os, &prefix, daemon, home.as_ref())), |rendered| {
        rendered.flatten().map(|(path, file)| (path, file.bytes)).collect()
    })?;
    let held = Held {
        jobs,
        logs: sized(&[("zirbana.tools.local.sync.log", 1_048_577), ("zirbana.tools.local.sync.log.1", 12), ("zirbana.tools.local.sync.log.2", 10), ("zirbana.tools.local.sync.log.3", 8)]),
        ..Held::default()
    };
    let rotated = BTreeMap::from([("zirbana.tools.local.sync".to_owned(), [1, 2].into_iter().filter_map(NonZero::new).collect())]);
    assert_eq!(
        plan_trim(os, EngineHome::User(home.as_ref()), &held),
        Trim { rotated, removed: set(&["zirbana.tools.local.sync.log.3"]), ..Trim::default() },
        "the declared 1 MiB limit and three-file total make room for the active log and two generations",
    );
    Ok(())
}

#[test]
fn orphan_logs_are_removed_only_with_complete_job_evidence() {
    let home = EngineHome::User(Path::new("/Users/dev"));
    let mut held = Held {
        copies: BTreeMap::from([("1.4.2".to_owned(), PathBuf::from("/Users/dev/.zirbana/engine/1.4.2/zirbana"))]),
        jobs: BTreeMap::from([
            (PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"), plist("zirbana.tools.local.sync", LIMIT)),
            (PathBuf::from("/Users/dev/.zirbana/daemons/zirbana.tools.local.manual.plist"), plist("zirbana.tools.local.manual", "")),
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
    };
    let removed = set(&[
        "zirbana.tools.local.sync.log.4",
        "zirbana.tools.local.sync-old.log",
        "zirbana.tools.local.old.log",
        "zirbana.tools.local.old.log.1",
        "zirbana.tools.local.old.log.4",
        "zirbana.tools.local.old.log.5",
        "zirbana.tools.local.gone.log.2",
    ]);
    assert_eq!(
        plan_trim(Os::Macos, home, &held),
        Trim { removed, copies: set(&["1.4.2"]), ..Trim::default() },
        "only recognized orphaned files and old generations of known jobs can be removed"
    );
    held.jobs.insert(PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"), b"truncated native job file".to_vec());
    assert_eq!(
        plan_trim(Os::Macos, home, &held),
        Trim { removed: set(&["zirbana.tools.local.sync.log.4"]), ..Trim::default() },
        "an unreadable job may reference old logs or engines, but cannot stop rotation for a recognized job",
    );
}

#[test]
fn journal_units_keep_their_engine_but_only_the_session_writes_a_file_on_linux() {
    let program = "/home/dev/.zirbana/engine/1.4.2/zirbana";
    let held = Held {
        copies: BTreeMap::from([("1.4.2".to_owned(), PathBuf::from(program))]),
        jobs: BTreeMap::from([
            (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tools.local.sync.service"), format!("[Service]\nExecStart=/opt/sync\nExecStartPost=+:{program} probe\n").into_bytes()),
            (PathBuf::from("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"), b"PATH=/usr/bin\n".to_vec()),
        ]),
        logs: sized(&[("zirbana.tools.local.sync.log", 50_000_001), ("zirbana.tools.local.sync.log.1", 1), ("zirbana.tools.local.gone.log", 1), ("session.log", 50_000_001), ("session.log.1", 1)]),
    };
    let removed = set(&["zirbana.tools.local.gone.log", "session.log.1"]);
    let want = Trim { removed, rotated: truncated(&["session"]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Linux, EngineHome::User(Path::new("/home/dev")), &held), want, "the probe still uses its engine, held {held:?}");
}

#[rstest]
#[case::home_holding_markup_on_a_mac(Os::Macos, "/Users/a&b<c>")]
#[case::home_needing_quotes_on_linux(Os::Linux, "/home/d $v%1")]
fn own_copy_the_timer_runs_stays_and_every_other_goes(#[case] os: Os, #[case] home: &str) -> Result<(), Failure> {
    let home = Path::new(home);
    let copies = ["1.4.2", env!("CARGO_PKG_VERSION")].map(|version| (version.to_owned(), home.join(format!(".zirbana/engine/{version}/zirbana"))));
    let held = Held { copies: copies.into(), jobs: timer(os, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(), ..Held::default() };
    assert_eq!(plan_trim(os, EngineHome::User(home), &held), Trim { copies: set(&["1.4.2"]), ..Trim::default() }, "on {os:?} under {}", home.display());
    Ok(())
}

#[test]
fn own_timer_log_past_the_default_limit_is_rotated_and_kept_while_its_list_names_it() -> Result<(), Failure> {
    let home = Path::new("/Users/dev");
    let name = housekeeping(EngineHome::User(home));
    let held = Held {
        jobs: timer(Os::Macos, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(),
        logs: sized(&[(format!("{name}.log").as_str(), 50_000_001), (format!("{name}.log.1").as_str(), 1)]),
        ..Held::default()
    };
    let want = Trim { rotated: truncated(&[&name]), removed: set(&[format!("{name}.log.1").as_str()]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Macos, EngineHome::User(home), &held), want, "a timer's log one byte past the 50 MB a daemon's logs default to, and the copy past its one file");
    Ok(())
}

#[test]
fn snapshot_roots_expire_when_removed_and_staging_gets_the_full_retention_window() {
    let retention = SignedDuration::from_mins(15);
    let boundary = NOW - retention;
    let entries = [
        ("existing-root", Entry::Standing),
        ("deleted-root", Entry::Gone),
        ("abandoned-staging", Entry::Staging { modified: boundary - SignedDuration::from_nanos(1) }),
        ("boundary-staging", Entry::Staging { modified: boundary }),
        ("recent-staging", Entry::Staging { modified: boundary + SignedDuration::from_nanos(1) }),
        ("future-mtime", Entry::Staging { modified: NOW + SignedDuration::from_secs(1) }),
    ];
    let ended = entries.into_iter().filter_map(|(name, entry)| entry.ended(NOW, retention).then_some(name)).collect::<Vec<_>>();
    assert_eq!(ended, ["deleted-root", "abandoned-staging"], "a staging entry exactly one sweep old may still be in use");
}
