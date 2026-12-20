mod expiry;
mod session;

use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, Network, Volume};
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_docker::deadline::Record;
use zirbana_docker::DockerError;
use zirbana_docker::project::SessionHome;
use zirbana_docker::sweep::{SessionObjects, Sweep, Observation, renewing, swept};
use zirbana_document::definition::DocumentError;
use zirbana_document::error::Refusal;
use zirbana_document::host::Os;
use zirbana_document::host::paths::EngineHome;
use zirbana_document::names::Name;
use zirbana_image::ImageError;
use zirbana_image::snapshot::{Entry, read_snapshots, remove_snapshots};
use zirbana_plan::resources::resolved;
use zirbana_supervisor::SupervisorError;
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
    Supervisor(#[from] SupervisorError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Plist(#[from] plist::Error),
    #[error("{}", _0.first())]
    Snapshots(NEVec<ImageError>),
    #[error(transparent)]
    Time(#[from] jiff::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> { pairs.iter().map(|&(label, value)| (label.to_owned(), value.to_owned())).collect() }

fn container(id: &str, pairs: &[(&str, &str)]) -> ContainerSummary { ContainerSummary { id: Some(id.to_owned()), labels: Some(labels(pairs)), ..ContainerSummary::default() } }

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
    let expiring = |id: &str, deadline: &str, generation: &str| container(id, &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", deadline), ("zirbana.expiry", generation)]);
    let record = |deadline: &str| -> Result<Record, jiff::Error> { Ok(Record { deadline: deadline.parse()?, accepted: 4 }) };
    let observed = Observation {
        containers: vec![
            expiring("past-by-a-nanosecond", "2026-11-24T11:59:59.999999999Z", &original),
            expiring("at-now", "2026-11-24T12:00:00Z", &original),
            expiring("file-ahead", "2026-11-24T11:00:00Z", &original),
            expiring("file-past", "2026-11-25T12:00:00Z", &revised),
            ContainerSummary {
                names: Some(vec!["/zirbana.tools.local.filed-by-name".to_owned()]),
                ..expiring("filed-by-name", "2026-11-24T11:00:00Z", &original)
            },
            expiring("file-unreadable", "2026-11-24T11:00:00Z", &original),
            expiring("unreadable-label", "soon", &revised),
            ContainerSummary { id: None, ..expiring("missing-id", "2026-11-24T11:00:00Z", &original) },
            container("legacy", &[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-24T11:00:00Z")]),
            container("missing-deadline", &[("zirbana.lifetime", "expiring")]),
            container("stable", &[("zirbana.lifetime", "stable"), ("zirbana.deadline", "2026-11-24T11:00:00Z")]),
        ],
        deadlines: BTreeMap::from([
            ("file-ahead".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("file-past".to_owned(), record("2026-11-24T11:59:59Z")?),
            ("zirbana.tools.local.filed-by-name".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("stable".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("gone".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("missing-deadline".to_owned(), record("2026-11-24T13:00:00Z")?),
        ]),
        unread_deadlines: set(&["file-unreadable"]),
        ..Observation::default()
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
    assert_eq!(sessions, BTreeMap::new(), "no container identifies a session");
    Ok(())
}

#[test]
fn session_sweep_groups_abandoned_objects_by_home_and_engine() -> Result<(), DockerError> {
    let home = tempfile::TempDir::new()?;
    let foreign = tempfile::TempDir::new()?;
    let home = SessionHome::new(EngineHome::User(home.path()))?;
    let foreign = SessionHome::new(EngineHome::User(foreign.path()))?.to_string();
    let scope = home.to_string();
    let held = |engine: &str, directory: &str| labels(&[("zirbana.session", "tools.local"), ("zirbana.engine", engine), ("zirbana.home", directory)]);
    let groups = [
        ("abandoned", held("1.4.2", &scope)),
        ("active", held("1.5.0", &scope)),
        ("other-abandoned", held("1.5.1-rc.1", &scope)),
        ("foreign", held("1.4.2", &foreign).into_iter().chain(labels(&[("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-24T11:00:00Z")])).collect()),
        ("broken-engine", held("../../other", &scope)),
        ("unowned", labels(&[("zirbana.session", "tools.local"), ("zirbana.home", &scope)])),
        ("unknown-home", labels(&[("zirbana.session", "tools.local"), ("zirbana.engine", "1.4.2")])),
        ("durable", labels(&[("zirbana.engine", "1.4.2"), ("zirbana.home", &scope)])),
    ];
    let observed = Observation {
        containers: groups.iter().map(|(id, marks)| ContainerSummary { id: Some(format!("{id}-container")), labels: Some(marks.clone()), ..ContainerSummary::default() }).collect(),
        networks: groups.iter().map(|(id, marks)| Network { id: Some(format!("{id}-network")), labels: Some(marks.clone()), ..Network::default() }).collect(),
        volumes: groups.into_iter().map(|(id, marks)| Volume { name: format!("{id}-volume"), labels: marks, ..Volume::default() }).collect(),
        answered: set(&["1.5.0"]),
        sockets: set(&["1.4.2", "1.6.0"]),
        home: Some(home),
        ..Observation::default()
    };
    let objects = SessionObjects { containers: set(&["abandoned-container"]), networks: set(&["abandoned-network"]), volumes: set(&["abandoned-volume"]) };
    let prerelease = SessionObjects { containers: set(&["other-abandoned-container"]), networks: set(&["other-abandoned-network"]), volumes: set(&["other-abandoned-volume"]) };
    let expected = Sweep {
        sessions: BTreeMap::from([("1.4.2".to_owned(), objects), ("1.5.1-rc.1".to_owned(), prerelease), ("1.6.0".to_owned(), SessionObjects::default())]),
        ..Sweep::default()
    };
    assert_eq!(swept(&observed, NOW), expected, "a lock without a socket keeps its engine, and a stale socket without objects remains removable");
    Ok(())
}

#[test]
fn sweeps_reap_only_inactive_helpers_older_than_one_interval() {
    let previous = NOW.as_second() - 15 * 60;
    let helper = |id: &str, state: Option<ContainerSummaryStateEnum>, created: Option<i64>| ContainerSummary { state, created, ..container(id, &[("zirbana.project", "helper")]) };
    let observed = Observation {
        containers: vec![
            helper("exited-before", Some(ContainerSummaryStateEnum::EXITED), Some(previous - 1)),
            helper("exited-at", Some(ContainerSummaryStateEnum::EXITED), Some(previous)),
            helper("created-before", Some(ContainerSummaryStateEnum::CREATED), Some(previous - 1)),
            helper("stopped-before", Some(ContainerSummaryStateEnum::STOPPED), Some(previous - 1)),
            helper("dead-before", Some(ContainerSummaryStateEnum::DEAD), Some(previous - 1)),
            helper("running", Some(ContainerSummaryStateEnum::RUNNING), Some(previous - 1)),
            helper("restarting", Some(ContainerSummaryStateEnum::RESTARTING), Some(previous - 1)),
            helper("paused", Some(ContainerSummaryStateEnum::PAUSED), Some(previous - 1)),
            helper("removing", Some(ContainerSummaryStateEnum::REMOVING), Some(previous - 1)),
            helper("exited-after", Some(ContainerSummaryStateEnum::EXITED), Some(previous + 1)),
            helper("undated", Some(ContainerSummaryStateEnum::EXITED), None),
            helper("stateless", None, Some(previous - 1)),
            ContainerSummary { state: Some(ContainerSummaryStateEnum::EXITED), created: Some(previous - 1), ..container("exited-app", &[]) },
        ],
        ..Observation::default()
    };
    let want = Sweep { containers: set(&["exited-before", "created-before", "stopped-before", "dead-before"]), ..Sweep::default() };
    assert_eq!(swept(&observed, NOW), want, "now 2026-11-24T12:00:00Z, the previous sweep 15 minutes earlier");
}

// --- [RENEWAL]

#[test]
fn only_identified_activity_renewals_request_traffic_evidence() {
    let expiring = |id: &str, renew, time| container(id, &[("zirbana.lifetime", "expiring"), ("zirbana.renew", renew), ("zirbana.time", time)]);
    let containers = [
        expiring("renewable", "activity", "1h"),
        ContainerSummary { id: None, ..expiring("unidentified", "activity", "1h") },
        container("untimed", &[("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity")]),
        container("unrenewed", &[("zirbana.lifetime", "expiring"), ("zirbana.time", "1h")]),
        expiring("unrecognized", "manual", "1h"),
        container("stable", &[("zirbana.lifetime", "stable"), ("zirbana.renew", "activity"), ("zirbana.time", "1h")]),
    ];
    let named = containers.map(|container| ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), ..container });
    let read = renewing(&named).map(|(observed, id)| (observed.id.as_deref(), id)).collect::<Vec<_>>();
    assert_eq!(read, [(Some("renewable"), "renewable")], "only the timed, owned Docker ID requests an activity sample across entries with the same logical name");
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
            ("zirbana.tools.local.manual.log.1", 1),
            ("zirbana.tools.local.variable.log", 1_048_577),
        ]),
        ..Held::default()
    };
    let want = Trim { rotated: truncated(&["zirbana.tools.local.past", "zirbana.tools.local.manual"]), removed: set(&["zirbana.tools.local.manual.log.1"]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held), want, "a limit of 1048576 bytes in an agent's list and a manual job's, held {held:?}");
}

#[test]
fn sparse_log_rotation_moves_existing_generations_without_overflow() {
    let name = "zirbana.tools.local.sync";
    let list = plist(name, &format!("{LIMIT}\t<key>ZirbanaLogsMaxFiles</key>\n\t<integer>{}</integer>\n", u32::MAX));
    let excess = format!("{name}.log.{}", u32::MAX);
    let held = Held {
        jobs: BTreeMap::from([(PathBuf::from("/Users/dev/Library/LaunchAgents").join(format!("{name}.plist")), list)]),
        logs: sized(&[(&format!("{name}.log"), 1_048_577), (&format!("{name}.log.2"), 1), (&format!("{name}.log.{}", u32::MAX - 2), 1), (&excess, 1)]),
        ..Held::default()
    };
    let rotated = BTreeMap::from([(name.to_owned(), [1, 3, u32::MAX - 1].into_iter().filter_map(NonZero::new).collect())]);
    let want = Trim { rotated, removed: set(&[&excess]), ..Trim::default() };
    assert_eq!(plan_trim(Os::Macos, EngineHome::User(Path::new("/Users/dev")), &held), want, "sparse archives move to their immediate successors inside the declared count");
}

#[test]
fn declared_log_policy_survives_rendering_for_launchd() -> Result<(), Failure> {
    let (os, home) = (Os::Macos, "/Users/dev");
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB","maxFiles":3}}]}}"#)?;
    let daemons = resolved(&document, os).map_err(SupervisorError::Refused)?.daemons;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let jobs = itertools::process_results(daemons.iter().map(|daemon| files(os, &prefix, daemon, home.as_ref())), |rendered| {
        rendered.flatten().map(|(path, file)| (path, file.bytes)).collect::<BTreeMap<_, _>>()
    })?;
    let rendered = jobs.values().map(|bytes| {
        let plist: plist::Value = plist::from_bytes(bytes)?;
        let size = plist.as_dictionary().and_then(|fields| fields.get("ZirbanaLogsMaxSize")).and_then(plist::Value::as_unsigned_integer);
        let count = plist.as_dictionary().and_then(|fields| fields.get("ZirbanaLogsMaxFiles")).and_then(plist::Value::as_unsigned_integer);
        Ok::<_, plist::Error>((size, count))
    }).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rendered, [(Some(1_048_576), Some(3))], "launchd receives the declared byte and file limits as plist integers");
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
            (
                PathBuf::from("/Users/other/Library/LaunchAgents/zirbana.tools.local.foreign.plist"),
                plist("zirbana.tools.local.foreign", LIMIT),
            ),
        ]),
        logs: sized(&[
            ("zirbana.tools.local.sync.log", 1_048_577),
            ("zirbana.tools.local.sync.log.4", 1),
            ("zirbana.tools.local.manual.log", 1),
            ("zirbana.tools.local.foreign.log", 1_048_577),
            ("zirbana.tools.local.sync-old.log", 1),
            ("zirbana.tools.local.old.log", 1),
            ("zirbana.tools.local.old.log.1", 1),
            ("zirbana.tools.local.old.log.4", 1),
            ("zirbana.tools.local.gone.log.2", 1),
            ("zirbana.tools.local.old.log.5", 1),
            ("zirbana.tools.local.old.log.0", 1),
            ("zirbana.tools.local.old.log.01", 1),
            ("zirbana.tools.local.old.log.4294967296", 1),
            ("session.log", 1),
            ("zirbana.log", 1),
            ("zirbana-other.log", 1),
        ]),
    };
    let removed = set(&[
        "zirbana.tools.local.sync.log.4",
        "zirbana.tools.local.foreign.log",
        "zirbana.tools.local.sync-old.log",
        "zirbana.tools.local.old.log",
        "zirbana.tools.local.old.log.1",
        "zirbana.tools.local.old.log.4",
        "zirbana.tools.local.old.log.5",
        "zirbana.tools.local.gone.log.2",
    ]);
    assert_eq!(
        plan_trim(Os::Macos, home, &held),
        Trim { removed, copies: set(&["1.4.2"]), rotated: truncated(&["zirbana.tools.local.sync"]) },
        "only recognized orphaned files and old generations of known jobs can be removed"
    );
    held.jobs.insert(PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"), b"truncated native job file".to_vec());
    assert_eq!(
        plan_trim(Os::Macos, home, &held),
        Trim { removed: set(&["zirbana.tools.local.sync.log.4"]), rotated: truncated(&["zirbana.tools.local.sync"]), ..Trim::default() },
        "an unreadable job may reference old logs or engines, but cannot stop rotation for a recognized job",
    );
}

#[test]
fn journal_units_keep_their_engine_but_only_the_session_writes_a_file_on_linux() {
    let home = Path::new("/home/dev ops%1");
    let program = home.join(".zirbana/engine/1.4.2/zirbana");
    let unused = home.join(".zirbana/engine/1.4.1/zirbana");
    let exec = program.display().to_string().replace('%', "%%");
    let held = Held {
        copies: BTreeMap::from([("1.4.2".to_owned(), program), ("1.4.1".to_owned(), unused.clone())]),
        jobs: BTreeMap::from([
            (home.join(".config/systemd/user/zirbana.tools.local.sync.service"),
                format!("[Service]\nExecStart=/opt/sync\nExecStartPost=+:\"{exec}\" probe\nStandardOutput=journal\n").into_bytes()),
            (home.join(".zirbana/daemons/zirbana.tools.local.sync.env"), format!("TOOL=\"{}\"\n", unused.display()).into_bytes()),
        ]),
        logs: sized(&[("zirbana.tools.local.sync.log", 50_000_001), ("zirbana.tools.local.sync.log.1", 1), ("zirbana.tools.local.gone.log", 1), ("session.log", 50_000_001), ("session.log.1", 1)]),
    };
    let removed = set(&["zirbana.tools.local.gone.log", "session.log.1"]);
    let want = Trim { removed, rotated: truncated(&["session"]), copies: set(&["1.4.1"]) };
    assert_eq!(plan_trim(Os::Linux, EngineHome::User(home), &held), want, "the quoted probe command still uses its engine, held {held:?}");
}

#[rstest]
#[case::home_holding_markup_on_a_mac(Os::Macos, "/Users/a&b<c>")]
#[case::home_needing_quotes_on_linux(Os::Linux, "/home/d $v%1")]
fn own_copy_the_timer_runs_stays_and_every_other_goes(#[case] os: Os, #[case] home: &str) -> Result<(), Failure> {
    let home = Path::new(home);
    let engine = env!("CARGO_PKG_VERSION");
    let prefix = format!("{engine}-old");
    let copies = [prefix.as_str(), engine, "1.4.2"].map(|version| (version.to_owned(), home.join(format!(".zirbana/engine/{version}/zirbana"))));
    let held = Held { copies: copies.into(), jobs: timer(os, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(), ..Held::default() };
    assert_eq!(plan_trim(os, EngineHome::User(home), &held), Trim { copies: set(&["1.4.2", &prefix]), ..Trim::default() }, "retain only the executable named by the native timer on {os:?} under {}", home.display());
    Ok(())
}

#[test]
fn own_timer_log_past_the_default_limit_is_rotated_and_kept_while_its_list_names_it() -> Result<(), Failure> {
    let home = Path::new("/Users/dev");
    let name = housekeeping(EngineHome::User(home));
    let mut held = Held {
        jobs: timer(Os::Macos, EngineHome::User(home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(),
        logs: sized(&[(format!("{name}.log").as_str(), 50_000_000), (format!("{name}.log.1").as_str(), 1)]),
        ..Held::default()
    };
    let boundary = plan_trim(Os::Macos, EngineHome::User(home), &held);
    held.logs.insert(format!("{name}.log"), 50_000_001);
    let exceeded = plan_trim(Os::Macos, EngineHome::User(home), &held);
    let removed = set(&[format!("{name}.log.1").as_str()]);
    assert_eq!((boundary, exceeded), (
        Trim { removed: removed.clone(), ..Trim::default() },
        Trim { rotated: truncated(&[&name]), removed, ..Trim::default() },
    ), "the timer retains one log and truncates only after the 50 MB limit");
    Ok(())
}

#[tokio::test]
async fn snapshot_cleanup_preserves_published_worktrees_and_the_full_staging_window() -> Result<(), Failure> {
    let home = tempfile::TempDir::new()?;
    let cache = home.path().join("snapshots");
    let project = home.path().join("project");
    let missing = home.path().join("deleted");
    let retention = SignedDuration::from_mins(15);
    let threshold = (NOW - retention).as_second().unsigned_abs();
    let [earlier, later] = [threshold - 1, threshold + 1];
    fs_err::create_dir(&project)?;
    [("active", &project, earlier), ("deleted", &missing, later)].into_iter().try_for_each(|(key, worktree, modified)| {
        let path = cache.join(key);
        fs_err::create_dir_all(&path)?;
        fs_err::write(path.join("config"), format!("[core]\nworktree = \"{}\"\n", worktree.display()))?;
        fs_err::File::open(path)?.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(modified))
    })?;
    let staging = [("old", earlier), ("boundary", threshold), ("new", later), ("future", threshold + 901)];
    staging.into_iter().try_for_each(|(key, seconds)| {
        let path = cache.join(key);
        fs_err::create_dir(&path)?;
        fs_err::write(path.join("in-progress"), key)?;
        fs_err::File::open(path)?.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
    })?;
    fs_err::write(cache.join(".ordinary-file"), b"unrelated")?;
    let expired = |seen: BTreeMap<_, Entry>, now| {
        seen.into_iter().filter_map(move |(key, entry)| entry.ended(now, retention).then_some(key)).collect::<BTreeSet<_>>()
    };
    let before = expired(read_snapshots(&cache).await?, NOW);
    let after = expired(read_snapshots(&cache).await?, NOW + SignedDuration::from_nanos(1));
    assert_eq!((before.clone(), after), (set(&["deleted", "old"]), set(&["boundary", "deleted", "old"])), "published roots use reachability, staging expires strictly after its write window");
    remove_snapshots(&cache, before, NonZero::<usize>::MIN).await.map_err(Failure::Snapshots)?;
    let remaining = read_snapshots(&cache).await?.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((remaining, fs_err::read(cache.join(".ordinary-file"))?), (set(&["active", "boundary", "future", "new"]), b"unrelated".to_vec()), "only the selected snapshot directories were removed");
    Ok(())
}
