mod expiry;

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde_json::{Value, json};
use tiny_http::{Method, Server};
use url::Url;
use zirbana::container::Logs;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana_build::WorkingTree;
use zirbana_deployment::development::cleanup::{EngineFiles, LogLimits, Prunable, plan, timer};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::manager;
use zirbana_deployment::ownership::{NAMESPACE, checkout, home_identity};
use zirbana_docker::expiry::{Deadline, Expired, Observation};
use zirbana_leases::endpoint::Endpoint;
use zirbana_machine::Machine;
use zirbana_placement::resources::{Os, resolved};
use zirbana_project_tests::decode;
use zirbana_service_manager::{InstalledService, Manager, Scope, ServiceId, ServiceManager};

// --- [CONSTANTS] -----------------------------------------------------------------------

const NOW: Timestamp = Timestamp::constant(1_795_521_600, 0);

const LIMIT: Logs = Logs { max_size: Size(NonZero::new(1_048_576).unwrap()), max_files: NonZero::<u32>::MIN };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> { pairs.iter().map(|&(label, value)| (label.to_owned(), value.to_owned())).collect() }

fn container(id: &str, pairs: &[(&str, &str)]) -> ContainerSummary { ContainerSummary { id: Some(id.to_owned()), labels: Some(labels(pairs)), ..ContainerSummary::default() } }

fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|&item| item.to_owned()).collect() }

fn truncated(names: &[&str]) -> BTreeMap<String, BTreeSet<NonZero<u32>>> { names.iter().map(|&name| (name.to_owned(), BTreeSet::new())).collect() }

fn sized(logs: &[(&str, u64)]) -> BTreeMap<String, u64> { logs.iter().map(|&(file, length)| (file.to_owned(), length)).collect() }

fn installed(name: &str, command: Option<&[&str]>) -> InstalledService {
    InstalledService { service: ServiceId::new(name.to_owned(), Scope::User), path: PathBuf::from(name), command: command.map(|words| words.iter().map(|&word| word.to_owned()).collect()) }
}

fn limits(stated: &[(&str, Logs)]) -> LogLimits { LogLimits(stated.iter().map(|&(name, limits)| (name.to_owned(), limits)).collect()) }

fn services(manager_kind: Manager, home: &Path) -> ServiceManager { ServiceManager { manager: manager_kind, ..manager(Machine::Local, home) } }

// --- [SWEEP]

#[test]
fn expiration_uses_the_record_in_force_and_preserves_the_evidence_for_removal() -> Result<(), Box<dyn Error>> {
    let [original, revised] = ["0123456789abcdef", "fedcba9876543210"].map(|bytes| bytes.repeat(4));
    let expiring = |id: &str, deadline: &str, generation: &str| container(id, &[("zirbana.time", "1h"), ("zirbana.deadline", deadline), ("zirbana.expiry", generation)]);
    let record = |deadline: &str| -> Result<Deadline, jiff::Error> { Ok(Deadline { at: deadline.parse()?, accepted: 4 }) };
    let observed = Observation {
        containers: vec![
            expiring("past-by-a-nanosecond", "2026-11-24T11:59:59.999999999Z", &original),
            expiring("at-now", "2026-11-24T12:00:00Z", &original),
            expiring("file-ahead", "2026-11-24T11:00:00Z", &original),
            expiring("file-past", "2026-11-25T12:00:00Z", &revised),
            expiring("file-unreadable", "2026-11-24T11:00:00Z", &original),
            expiring("unreadable-label", "soon", &revised),
            ContainerSummary { id: None, ..expiring("missing-id", "2026-11-24T11:00:00Z", &original) },
            container("missing-deadline", &[("zirbana.time", "1h")]),
            container("stable", &[("zirbana.deadline", "2026-11-24T11:00:00Z")]),
        ],
        deadlines: BTreeMap::from([
            ("file-ahead".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("file-past".to_owned(), record("2026-11-24T11:59:59Z")?),
            ("stable".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("gone".to_owned(), record("2026-11-24T13:00:00Z")?),
            ("missing-deadline".to_owned(), record("2026-11-24T13:00:00Z")?),
        ]),
        unread: set(&["file-unreadable"]),
    };
    let Expired { containers, deadlines, lifetimes } = observed.expired(&NAMESPACE, NOW, NOW);
    assert_eq!(containers, set(&["past-by-a-nanosecond", "file-past"]), "expiration uses the effective deadline for each Docker ID");
    assert_eq!(deadlines, set(&["file-past", "stable", "gone"]), "held expiring IDs keep their readable records");
    let expected =
        BTreeMap::from([("past-by-a-nanosecond".to_owned(), (original.clone(), "2026-11-24T11:59:59.999999999Z".parse()?)), ("file-past".to_owned(), (revised, "2026-11-24T11:59:59Z".parse()?))]);
    assert_eq!(lifetimes, expected, "removal must carry the observed generation and effective deadline for each expired container");
    Ok(())
}

#[test]
fn pruning_removes_each_abandoned_session_of_this_home_and_leaves_active_and_foreign_ones() -> Result<(), Box<dyn Error>> {
    let (home, foreign) = (tempfile::TempDir::new_in("/tmp")?, tempfile::TempDir::new_in("/tmp")?);
    let directory = EngineHome::User(home.path());
    let (scope, foreign) = (home_identity(directory)?, home_identity(EngineHome::User(foreign.path()))?);
    let held = |engine: &str, directory: &str| labels(&[("zirbana.session", "tools.local"), ("zirbana.engine", engine), ("zirbana.home", directory)]);
    let groups = [
        ("abandoned", held("1.4.2", &scope)),
        ("active", held("1.5.0", &scope)),
        ("other-abandoned", held("1.5.1-rc.1", &scope)),
        ("foreign", held("1.4.2", &foreign)),
        ("broken-engine", held("../../other", &scope)),
        ("unowned", labels(&[("zirbana.session", "tools.local"), ("zirbana.home", &scope)])),
        ("unknown-home", labels(&[("zirbana.session", "tools.local"), ("zirbana.engine", "1.4.2")])),
        ("durable", labels(&[("zirbana.engine", "1.4.2"), ("zirbana.home", &scope)])),
    ];
    let endpoint = |version| Endpoint {
        socket: directory.path(Location::Socket { version }),
        socket_lock: directory.path(Location::SocketLock { version }),
        session_lock: directory.path(Location::SessionLock { version }),
    };
    let _active = endpoint("1.5.0").claim()?;
    drop(std::os::unix::net::UnixListener::bind(endpoint("1.6.0").socket)?);

    let server = Arc::new(Server::http_unix(&home.path().join("docker.sock")).map_err(io::Error::other)?);
    let peer = Arc::clone(&server);
    let docker = thread::spawn(move || -> io::Result<BTreeSet<String>> {
        let mut removed = BTreeSet::new();
        for request in peer.incoming_requests() {
            let url = Url::parse("http://docker").and_then(|base| base.join(request.url())).map_err(io::Error::other)?;
            let mut filters = url
                .query_pairs()
                .find(|(key, _)| key == "filters")
                .map(|(_, text)| zirbana::decoding::read::<BTreeMap<String, Vec<String>>>(text.as_bytes()))
                .transpose()
                .map_err(io::Error::other)?
                .unwrap_or_default();
            let (stated, attached) = (filters.remove("label").unwrap_or_default(), filters.contains_key("network"));
            let matching = groups.iter().filter(|(_, marks)| {
                !attached && stated.iter().all(|label| label.split_once('=').map_or_else(|| marks.contains_key(label), |(key, value)| marks.get(key).is_some_and(|held| held == value)))
            });
            let listed = |kind: &str| matching.clone().filter(|(id, _)| !removed.contains(&format!("{id}-{kind}"))).map(|(id, marks)| (format!("{id}-{kind}"), marks)).collect::<Vec<_>>();
            let segments = url.path().trim_start_matches('/').split('/').skip_while(|segment| segment.starts_with('v') && *segment != "volumes").collect::<Vec<_>>();
            let named = |id: &str| groups.iter().find_map(|(group, marks)| id.strip_prefix(group)?.starts_with('-').then_some(marks)).filter(|_| !removed.contains(id));
            let (status, body) = match (request.method(), segments.as_slice()) {
                (Method::Get, ["containers", "json"]) => (200, json!(listed("container").iter().map(|(id, marks)| json!({"Id":id, "Labels":marks, "State":"exited"})).collect::<Vec<_>>())),
                (Method::Get, ["networks"]) => (200, json!(listed("network").iter().map(|(id, marks)| json!({"Id":id, "Name":id, "Labels":marks})).collect::<Vec<_>>())),
                (Method::Get, ["volumes"]) => {
                    let volumes = listed("volume").iter().map(|(id, marks)| json!({"Name":id, "Labels":marks, "Driver":"local", "Mountpoint":"/", "Scope":"local", "Options":{}})).collect::<Vec<_>>();
                    (200, json!({"Volumes":volumes, "Warnings":[]}))
                }
                (Method::Get, ["containers", id, "json"]) if let Some(marks) = named(id) => (200, json!({"Id":id, "Config":{"Labels":marks}, "State":{"Status":"exited"}})),
                (Method::Get, ["networks", id]) if let Some(marks) = named(id) => (200, json!({"Id":id, "Name":id, "Labels":marks})),
                (Method::Get, ["volumes", id]) if let Some(marks) = named(id) => (200, json!({"Name":id, "Labels":marks, "Driver":"local", "Mountpoint":"/", "Scope":"local", "Options":{}})),
                (Method::Get, ["info" | "version" | "_ping"]) => (200, json!({"ApiVersion":"1.52", "MinAPIVersion":"1.40", "Os":"linux", "Arch":"amd64"})),
                (Method::Post, ["containers", _, "stop"]) => (304, Value::Null),
                (Method::Delete, [_, id]) => {
                    removed.insert((*id).to_owned());
                    (204, Value::Null)
                }
                _ => (404, json!({"message":"no such object"})),
            };
            let body = if matches!(status, 204 | 304) { String::new() } else { body.to_string() };
            let mut answer = request.into_writer();
            write!(answer, "HTTP/1.1 {status} \r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;
            answer.flush()?;
        }
        Ok(removed)
    });
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .arg("prune")
        .env("HOME", home.path())
        .env("DOCKER_HOST", format!("unix://{}", home.path().join("docker.sock").display()))
        .env_remove("DOCKER_CONTEXT")
        .env_remove("ZIRBANA_LOG")
        .output()?;
    server.unblock();
    let removed = docker.join().map_err(|_| "the Docker peer panicked")??;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let abandoned = ["abandoned", "other-abandoned"].into_iter().flat_map(|group| ["container", "network", "volume"].map(|kind| format!("{group}-{kind}"))).collect::<BTreeSet<_>>();
    assert_eq!(removed, abandoned, "a lock without a socket keeps its engine, and another home's objects stay");
    assert!(!fs_err::exists(endpoint("1.6.0").socket)?, "a stale socket without objects is removable");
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
            helper("running", Some(ContainerSummaryStateEnum::RUNNING), Some(previous - 1)),
            helper("undated", Some(ContainerSummaryStateEnum::EXITED), None),
            ContainerSummary { state: Some(ContainerSummaryStateEnum::EXITED), created: Some(previous - 1), ..container("exited-app", &[]) },
        ],
        ..Observation::default()
    };
    let expired = observed.expired(&NAMESPACE, NOW, Timestamp::constant(previous, 0));
    assert_eq!(expired, Expired { containers: set(&["exited-before", "created-before"]), ..Expired::default() }, "now 2026-11-24T12:00:00Z, the previous sweep 15 minutes earlier");
}

// --- [RENEWAL]

#[test]
fn only_identified_activity_renewals_request_traffic_evidence() {
    let containers =
        [container("renewable", &[("zirbana.renew", "activity"), ("zirbana.time", "1h")]), container("unrenewed", &[("zirbana.time", "1h")]), container("stable", &[("zirbana.renew", "activity")])];
    let named = containers.map(|container| ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), ..container });
    let observed = Observation { containers: named.into(), ..Observation::default() };
    let read = observed.renewable(&NAMESPACE).map(|(observed, id)| (observed.id.as_deref(), id)).collect::<Vec<_>>();
    assert_eq!(read, [(Some("renewable"), "renewable")], "only the timed, owned Docker ID requests an activity sample across entries with the same logical name");
}

// --- [CHECKOUTS]

#[rstest]
#[case::two_words("Shop_v2", "zirbana.tools.local-shop-v2-")]
#[case::no_letter_a_name_holds("\u{645}\u{63a}\u{627}\u{632}\u{647}", "zirbana.tools.local-")]
#[case::longer_than_a_name("a-worktree-whose-folder-says-everything-its-branch-is-about-and-more", "zirbana.tools.local-a-worktree-whose-folder-says-everything-its-")]
fn each_folder_has_a_project_its_containers_name(#[case] folder: &str, #[case] prefix: &str) -> Result<(), Box<dyn Error>> {
    let backend = Name::try_new("tools")?;
    let [first, second] = ["/work/one", "/work/two"].map(|parent| checkout(&backend, &Path::new(parent).join(folder)));
    let [name, other] = [&first, &second].map(|project| project.container_name("web"));
    let digest = name.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(".web")).ok_or_else(|| name.clone())?;
    assert_eq!((digest.len(), name == other, first == checkout(&backend, &Path::new("/work/one").join(folder))), (12, false, true), "{name} and {other}");
    Ok(())
}

// --- [ENGINE_FILES]

#[test]
fn logs_rotate_above_the_limit_recorded_for_their_service() {
    let names = ["past", "at", "manual", "unstated"].map(|name| format!("zirbana.tools.local.{name}"));
    let [past, at, manual, unstated] = names.each_ref().map(String::as_str);
    let files = EngineFiles {
        services: names.iter().map(|name| installed(name, Some(&[]))).collect(),
        logs: sized(&[
            ("zirbana.tools.local.past.log", 1_048_577),
            ("zirbana.tools.local.at.log", 1_048_576),
            ("zirbana.tools.local.manual.log", 1_048_577),
            ("zirbana.tools.local.manual.log.1", 1),
            ("zirbana.tools.local.unstated.log", 1_048_577),
        ]),
        log_limits: limits(&[(past, LIMIT), (at, LIMIT), (manual, LIMIT)]),
        ..EngineFiles::default()
    };
    let want = Prunable { rotated: truncated(&[past, manual]), removed: set(&["zirbana.tools.local.manual.log.1"]), ..Prunable::default() };
    assert_eq!(plan(EngineHome::User(Path::new("/Users/dev")), &files), want, "a limit of 1048576 bytes for three services and none for {unstated}");
}

#[test]
fn sparse_log_rotation_moves_existing_generations_without_overflow() {
    let name = "zirbana.tools.local.sync";
    let excess = format!("{name}.log.{}", u32::MAX);
    let files = EngineFiles {
        services: vec![installed(name, Some(&[]))],
        logs: sized(&[(&format!("{name}.log"), 1_048_577), (&format!("{name}.log.2"), 1), (&format!("{name}.log.{}", u32::MAX - 2), 1), (&excess, 1)]),
        log_limits: limits(&[(name, Logs { max_files: NonZero::<u32>::MAX, ..LIMIT })]),
        ..EngineFiles::default()
    };
    let rotated = BTreeMap::from([(name.to_owned(), [1, 3, u32::MAX - 1].into_iter().filter_map(NonZero::new).collect())]);
    let want = Prunable { rotated, removed: set(&[&excess]), ..Prunable::default() };
    assert_eq!(plan(EngineHome::User(Path::new("/Users/dev")), &files), want, "sparse archives move to their immediate successors inside the declared count");
}

#[test]
fn declared_log_policy_survives_its_record() -> Result<(), Box<dyn Error>> {
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"logs":{"maxSize":"1MiB","maxFiles":3}}]}}"#)?;
    let daemons = resolved(&document, Os::Macos).map_err(|refusals| refusals.first().to_string())?.daemons;
    let name = "zirbana.tools.local.sync";
    let stated = LogLimits(daemons.iter().filter_map(|daemon| Some((name.to_owned(), daemon.logs?))).collect());
    let files = EngineFiles {
        services: vec![installed(name, Some(&[]))],
        logs: sized(&[("zirbana.tools.local.sync.log", 1_048_577), ("zirbana.tools.local.sync.log.1", 12), ("zirbana.tools.local.sync.log.2", 10), ("zirbana.tools.local.sync.log.3", 8)]),
        log_limits: zirbana::decoding::read(&serde_json::to_vec(&stated)?)?,
        ..EngineFiles::default()
    };
    let rotated = BTreeMap::from([(name.to_owned(), [1, 2].into_iter().filter_map(NonZero::new).collect())]);
    assert_eq!(
        plan(EngineHome::User(Path::new("/Users/dev")), &files),
        Prunable { rotated, removed: set(&["zirbana.tools.local.sync.log.3"]), ..Prunable::default() },
        "the declared 1 MiB limit and three-file total make room for the active log and two generations",
    );
    Ok(())
}

#[test]
fn orphan_logs_are_removed_only_with_complete_service_evidence() {
    let home = EngineHome::User(Path::new("/Users/dev"));
    let mut files = EngineFiles {
        engines: BTreeMap::from([("1.4.2".to_owned(), PathBuf::from("/Users/dev/.zirbana/engine/1.4.2/zirbana"))]),
        services: vec![installed("zirbana.tools.local.sync", Some(&["/opt/sync"])), installed("zirbana.tools.local.manual", Some(&["/opt/manual"]))],
        logs: sized(&[
            ("zirbana.tools.local.sync.log", 1_048_577),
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
            ("zirbana.tools.local.old.log.4294967296", 1),
            ("session.log", 1),
            ("zirbana.log", 1),
            ("zirbana-other.log", 1),
        ]),
        log_limits: limits(&[("zirbana.tools.local.sync", LIMIT)]),
        ..EngineFiles::default()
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
        plan(home, &files),
        Prunable { removed, engines: set(&["1.4.2"]), rotated: truncated(&["zirbana.tools.local.sync"]) },
        "only recognized orphaned files and old generations of known services can be removed"
    );
    files.services.push(installed("zirbana.tools.local.old", None));
    assert_eq!(
        plan(home, &files),
        Prunable { removed: set(&["zirbana.tools.local.sync.log.4"]), rotated: truncated(&["zirbana.tools.local.sync"]), ..Prunable::default() },
        "an unreadable service may reference old logs or engines, but cannot stop rotation for a recognized one",
    );
}

#[tokio::test]
async fn journal_units_keep_their_engine_but_only_the_session_writes_a_file_on_linux() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let home = folder.path().join("dev ops%1");
    let program = home.join(".zirbana/engine/1.4.2/zirbana");
    let unused = home.join(".zirbana/engine/1.4.1/zirbana");
    let exec = program.display().to_string().replace('%', "%%");
    [
        (home.join(".config/systemd/user/zirbana.tools.local.sync.service"), format!("[Service]\nExecStart=/opt/sync\nExecStartPost=+:\"{exec}\" probe\nStandardOutput=journal\n")),
        (home.join(".zirbana/daemons/zirbana.tools.local.sync.env"), format!("TOOL=\"{}\"\n", unused.display())),
    ]
    .into_iter()
    .try_for_each(|(path, text)| fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, text)))?;
    let files = EngineFiles {
        engines: BTreeMap::from([("1.4.2".to_owned(), program), ("1.4.1".to_owned(), unused)]),
        services: services(Manager::Systemd, &home).installed("zirbana.", Scope::User).await.map_err(|failures| failures.first().to_string())?,
        logs: sized(&[("zirbana.tools.local.sync.log", 50_000_001), ("zirbana.tools.local.sync.log.1", 1), ("zirbana.tools.local.gone.log", 1), ("session.log", 50_000_001), ("session.log.1", 1)]),
        ..EngineFiles::default()
    };
    let want = Prunable { removed: set(&["zirbana.tools.local.gone.log", "session.log.1"]), rotated: truncated(&["session"]), engines: set(&["1.4.1"]) };
    assert_eq!(plan(EngineHome::User(&home), &files), want, "the quoted probe command still uses its engine, seen {files:?}");
    Ok(())
}

#[rstest]
#[case::home_holding_markup_on_a_mac(Manager::Launchd, "a&b<c>")]
#[case::home_needing_quotes_on_linux(Manager::Systemd, "d $v%1")]
#[tokio::test]
async fn engine_the_timer_runs_stays_and_every_other_goes(#[case] native: Manager, #[case] home: &str) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let home = folder.path().join(home);
    let selected = env!("CARGO_PKG_VERSION");
    let older = format!("{selected}-old");
    let engines = [older.as_str(), selected, "1.4.2"].map(|version| (version.to_owned(), home.join(format!(".zirbana/engine/{version}/zirbana"))));
    let services = services(native, &home);
    services
        .schedule_files(&timer(&services, EngineHome::User(&home))?)?
        .into_iter()
        .try_for_each(|(path, file)| fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, file.bytes)))?;
    let files = EngineFiles {
        current: engines.iter().find(|(version, _)| version == selected).map(|(_, engine)| engine.clone()),
        engines: engines.into(),
        services: services.installed("zirbana.", Scope::User).await.map_err(|failures| failures.first().to_string())?,
        ..EngineFiles::default()
    };
    assert_eq!(
        plan(EngineHome::User(&home), &files),
        Prunable { engines: set(&["1.4.2", &older]), ..Prunable::default() },
        "retain only the engine the {native} timer selects under {}",
        home.display()
    );
    Ok(())
}

#[tokio::test]
async fn snapshot_cleanup_preserves_published_worktrees_and_the_full_staging_window() -> Result<(), Box<dyn Error>> {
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
    let remaining = || -> io::Result<BTreeSet<String>> { fs_err::read_dir(&cache)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect() };
    let (removed, failures) = WorkingTree::prune(cache.clone(), NOW - retention).await?;
    assert_eq!(
        (removed, failures.len(), remaining()?),
        (2, 0, set(&[".ordinary-file", "active", "boundary", "future", "new"])),
        "published roots use reachability, staging keeps its whole write window"
    );
    let (removed, failures) = WorkingTree::prune(cache.clone(), NOW - retention + SignedDuration::from_nanos(1)).await?;
    assert_eq!((removed, failures.len(), remaining()?), (1, 0, set(&[".ordinary-file", "active", "future", "new"])), "staging expires strictly after its write window");
    assert_eq!(fs_err::read(cache.join(".ordinary-file"))?, b"unrelated");
    Ok(())
}
