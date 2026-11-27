use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_document::decoded;
use zirbana_planner::docker::{self, Steps, Wanted};
use zirbana_planner::guest::Guest;
use zirbana_planner::plan::{Install, Plan, installed};
use zirbana_planner::supervisor;
use zirbana_resolver::placed;
use zirbana_types::Scope;

fn change(name: &str, scope: Scope, act: supervisor::Act) -> supervisor::Change { supervisor::Change { name: name.to_owned(), scope, act, upload: None, ready: None } }

fn files() -> BTreeMap<PathBuf, Vec<u8>> { BTreeMap::from([(PathBuf::from("/home/ada/Library/LaunchAgents/zirbana.tools.local.sync.plist"), b"<plist/>".to_vec())]) }

fn installed_as_written() -> Install { Install { version: "1.4.2".to_owned(), differs: false, timer: change("zirbana.tend", Scope::User, supervisor::Act::Unchanged) } }

const UNCHANGED: &str = "engine 1.4.2: unchanged\ntimer zirbana.tend: unchanged\n";

fn unchanged_rows() -> serde_json::Value { json!([{ "thing": "engine", "name": "1.4.2", "change": "unchanged" }, { "thing": "timer", "name": "zirbana.tend", "change": "unchanged" }]) }

#[rstest]
#[case::no_guest_of_a_computer_with_none(None, None)]
#[case::never_made(Some(Guest::Make), Some("start"))]
#[case::stopped(Some(Guest::Made { running: false, edits: None }), Some("start"))]
#[case::stopped_at_another_size(Some(Guest::Made { running: false, edits: Some(nev![".memory = \"2147483648\"".to_owned()]) }), Some("restart"))]
#[case::running(Some(Guest::Made { running: true, edits: None }), Some("unchanged"))]
#[case::running_at_another_size(Some(Guest::Made { running: true, edits: Some(nev![".cpus = 4".to_owned()]) }), Some("restart"))]
fn guest_line_names_what_the_guest_needs_before_the_engine_s_lines(#[case] guest: Option<Guest>, #[case] act: Option<&str>) -> serde_json::Result<()> {
    let plan = Plan::Local { guest: guest.clone(), restarted: Vec::new(), install: installed_as_written(), containers: Some(Steps::default()), daemons: Vec::new() };
    let text = act.map_or_else(|| UNCHANGED.to_owned(), |act| format!("guest: {act}\n{UNCHANGED}"));
    let rows = json!({ "engine": unchanged_rows(), "restarted": [], "guest": act, "containers": [], "daemons": [] });
    assert_eq!((plan.to_string(), serde_json::to_value(&plan)?), (text, rows), "{guest:?} as text and as JSON");
    Ok(())
}

#[test]
fn each_change_prints_its_thing_its_name_and_what_it_does_in_the_order_apply_takes() -> serde_json::Result<()> {
    const GHCR: &str = "ghcr.io/bsamiee/zirbana-postgres:19";
    const MEMBER: &str = "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e";
    let wanted =
        |name: &str| Wanted { name: name.to_owned(), body: ContainerCreateBody::default(), started: true, helper: None, uploads: Vec::new(), routes: nev![docker::Route::Registry(String::new())] };
    let network = NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() };
    let build = docker::Route::Build { dockerfile: "", base: "postgres:19@sha256:aa", platform: "linux/arm64".to_owned(), epoch: 1, tag: "ghcr.io/bsamiee/zirbana-postgres:19" };
    let member_routes =
        nev![docker::Route::Registry(format!("ghcr.io/bsamiee/zirbana-postgres:19@{MEMBER}")), docker::Route::Registry(format!("docker.io/bsamiee/zirbana-postgres:19@{MEMBER}")), build];
    let containers = Steps {
        prepared: vec![
            docker::Change::Pull(docker::Image { name: "busybox:1.37.0".to_owned(), digest: format!("sha256:{}", "7".repeat(64)), routes: nev![docker::Route::Registry("busybox:1.37.0".to_owned())] }),
            docker::Change::Pull(docker::Image { name: MEMBER.to_owned(), digest: MEMBER.to_owned(), routes: member_routes }),
            docker::Change::CreateNetwork(network),
            docker::Change::CreateVolume { name: "zirbana.tools.local.postgres".to_owned(), body: VolumeCreateRequest::default() },
            docker::Change::Remove { name: "zirbana.tools.local.old".to_owned() },
        ],
        wanted: vec![
            docker::Change::Create(wanted("zirbana.tools.local.search")),
            docker::Change::Recreate(wanted("zirbana.tools.local.cache")),
            docker::Change::Update { name: "zirbana.tools.local.queue".to_owned(), body: ContainerUpdateBody::default() },
            docker::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
        ],
        pooled: vec![docker::Change::Create(wanted("zirbana.tools.local.postgres-pgbouncer"))],
        cleared: vec![docker::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned() }],
    };
    let daemons = vec![
        change("zirbana.tools.local.sync", Scope::System, supervisor::Act::Remove(BTreeSet::from([PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")]))),
        change("zirbana.tools.local.sync", Scope::User, supervisor::Act::Load(files())),
        change("zirbana.tools.local.relay", Scope::User, supervisor::Act::Reload(files())),
        change("zirbana.tools.local.backfill", Scope::User, supervisor::Act::Write(files())),
        change("zirbana.tools.local.exporter", Scope::User, supervisor::Act::Unchanged),
    ];
    let plan = Plan::Local { guest: None, restarted: Vec::new(), install: installed_as_written(), containers: Some(containers), daemons };
    let text = concat!(
        "engine 1.4.2: unchanged\n",
        "timer zirbana.tend: unchanged\n",
        "image busybox:1.37.0: pull\n",
        "image ghcr.io/bsamiee/zirbana-postgres:19@sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e, ",
        "docker.io/bsamiee/zirbana-postgres:19@sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e, ",
        "a build of ghcr.io/bsamiee/zirbana-postgres:19 for linux/arm64: pull\n",
        "network zirbana.tools.local: create\n",
        "volume zirbana.tools.local.postgres: create\n",
        "container zirbana.tools.local.old: remove\n",
        "container zirbana.tools.local.search: create\n",
        "container zirbana.tools.local.cache: recreate\n",
        "container zirbana.tools.local.queue: update\n",
        "container zirbana.tools.local.mail: unchanged\n",
        "container zirbana.tools.local.postgres-pgbouncer: create\n",
        "network zirbana.tools.other: remove\n",
        "daemon zirbana.tools.local.sync: remove\n",
        "daemon zirbana.tools.local.sync: load\n",
        "daemon zirbana.tools.local.relay: reload\n",
        "daemon zirbana.tools.local.backfill: write\n",
        "daemon zirbana.tools.local.exporter: unchanged\n",
    );
    assert_eq!(plan.to_string(), text, "a computer with no guest prints no guest's line, and every change in the order of its steps");
    let row = |thing: &str, name: &str, change: &str| json!({ "thing": thing, "name": name, "change": change });
    let rows = json!({
        "engine": unchanged_rows(),
        "guest": null,
        "restarted": [],
        "containers": [
            row("image", "busybox:1.37.0", "pull"),
            row("image", &format!("{GHCR}@{MEMBER}, docker.io/bsamiee/zirbana-postgres:19@{MEMBER}, a build of {GHCR} for linux/arm64"), "pull"),
            row("network", "zirbana.tools.local", "create"),
            row("volume", "zirbana.tools.local.postgres", "create"),
            row("container", "zirbana.tools.local.old", "remove"),
            row("container", "zirbana.tools.local.search", "create"),
            row("container", "zirbana.tools.local.cache", "recreate"),
            row("container", "zirbana.tools.local.queue", "update"),
            row("container", "zirbana.tools.local.mail", "unchanged"),
            row("container", "zirbana.tools.local.postgres-pgbouncer", "create"),
            row("network", "zirbana.tools.other", "remove"),
        ],
        "daemons": [
            row("daemon", "zirbana.tools.local.sync", "remove"),
            row("daemon", "zirbana.tools.local.sync", "load"),
            row("daemon", "zirbana.tools.local.relay", "reload"),
            row("daemon", "zirbana.tools.local.backfill", "write"),
            row("daemon", "zirbana.tools.local.exporter", "unchanged"),
        ],
    });
    assert_eq!(serde_json::to_value(&plan)?, rows, "the same rows as JSON");
    Ok(())
}

#[test]
fn a_plan_on_linux_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> serde_json::Result<()> {
    let daemons = vec![change("zirbana.tools.local.sync", Scope::User, supervisor::Act::Load(files()))];
    let plan = Plan::Local { guest: None, restarted: Vec::new(), install: installed_as_written(), containers: None, daemons };
    let daemon = json!([{ "thing": "daemon", "name": "zirbana.tools.local.sync", "change": "load" }]);
    assert_eq!(
        (plan.to_string(), serde_json::to_value(&plan)?),
        (
            format!("{UNCHANGED}containers: planned once Docker answers\ndaemon zirbana.tools.local.sync: load\n"),
            json!({ "engine": unchanged_rows(), "restarted": [], "guest": null, "containers": null, "daemons": daemon })
        ),
        "no guest's line, and the containers' line where their rows would sit, before the daemons'"
    );
    Ok(())
}

// --- [INSTALL]

fn timer_files(bytes: &[u8]) -> BTreeMap<PathBuf, Vec<u8>> {
    BTreeMap::from([
        (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tend.service"), b"[Service]\n".to_vec()),
        (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tend.timer"), bytes.to_vec()),
    ])
}

#[rstest]
#[case::first_install(true, BTreeMap::new(), Some(false), supervisor::Act::Load(timer_files(b"[Timer]\n")))]
#[case::unloaded_with_its_files_written(false, timer_files(b"[Timer]\n"), Some(false), supervisor::Act::Load(timer_files(b"[Timer]\n")))]
#[case::loaded_with_its_files_written(false, timer_files(b"[Timer]\n"), Some(true), supervisor::Act::Unchanged)]
#[case::loaded_with_a_file_of_other_bytes(true, timer_files(b"[Timer]\nOnCalendar=hourly\n"), Some(true), supervisor::Act::Reload(timer_files(b"[Timer]\n")))]
#[case::loaded_with_a_file_absent(
    false,
    BTreeMap::from([(PathBuf::from("/home/dev/.config/systemd/user/zirbana.tend.timer"), b"[Timer]\n".to_vec())]),
    Some(true),
    supervisor::Act::Reload(timer_files(b"[Timer]\n"))
)]
#[case::no_supervisor_and_no_files(true, BTreeMap::new(), None, supervisor::Act::Write(timer_files(b"[Timer]\n")))]
#[case::no_supervisor_and_a_file_of_other_bytes(false, timer_files(b"[Timer]\nOnCalendar=hourly\n"), None, supervisor::Act::Write(timer_files(b"[Timer]\n")))]
#[case::no_supervisor_and_its_files_written(false, timer_files(b"[Timer]\n"), None, supervisor::Act::Unchanged)]
fn engine_installs_its_copy_where_it_differs_and_its_timer_where_its_files_differ_or_it_is_unloaded(
    #[case] differs: bool,
    #[case] held: BTreeMap<PathBuf, Vec<u8>>,
    #[case] loaded: Option<bool>,
    #[case] act: supervisor::Act,
) {
    let install = installed("1.4.2", differs, Scope::User, "zirbana.tend".to_owned(), timer_files(b"[Timer]\n"), &held, loaded);
    assert_eq!(
        install,
        Install { version: "1.4.2".to_owned(), differs, timer: change("zirbana.tend", Scope::User, act) },
        "copy differs {differs}, timer loaded {loaded:?}, held {:?}",
        held.keys().collect::<Vec<_>>()
    );
}

#[rstest]
#[case::copy_written_and_timer_reloaded(true, supervisor::Act::Reload(files()), "engine 1.4.2: write\ntimer zirbana.tend: reload\n", "write", "reload")]
#[case::copy_unchanged_and_timer_written(false, supervisor::Act::Write(files()), "engine 1.4.2: unchanged\ntimer zirbana.tend: write\n", "unchanged", "write")]
fn each_install_prints_the_engine_and_its_timer(#[case] differs: bool, #[case] act: supervisor::Act, #[case] text: &str, #[case] copy: &str, #[case] timer: &str) -> serde_json::Result<()> {
    let install = Install { version: "1.4.2".to_owned(), differs, timer: change("zirbana.tend", Scope::User, act) };
    let plan = Plan::Local { guest: None, restarted: Vec::new(), install, containers: Some(Steps::default()), daemons: Vec::new() };
    let engine = json!([{ "thing": "engine", "name": "1.4.2", "change": copy }, { "thing": "timer", "name": "zirbana.tend", "change": timer }]);
    assert_eq!(
        (plan.to_string(), serde_json::to_value(&plan)?),
        (text.to_owned(), json!({ "engine": engine, "restarted": [], "guest": null, "containers": [], "daemons": [] })),
        "the engine's copy and its timer, as text and as JSON"
    );
    Ok(())
}

#[test]
fn a_named_environment_prints_where_each_thing_runs() -> Result<(), Box<dyn core::error::Error>> {
    let document = format!(
        r#"{{"schema":"{}","backend":"studio","network":"tailscale.tailnet","forms":["doppler.project","cloudflare.r2"],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"files":{{"bucket":{{}}}}}},
        "processes":{{"web":{{"port":3000}},"work":{{}}}}}}],
        "environments":[{{"id":"environment:production","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"forms":["cloudflare.r2"],
        "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
        "instances":[{{"part":"postgres","id":"instance:main"}}],
        "containers":[{{"id":"container:search","image":"busybox@sha256:{}","port":8080}}],
        "routes":[{{"target":"container:search","subdomain":"search"}}],
        "daemons":[{{"id":"daemon:sync","command":["sync"]}}],
        "place":[{{"thing":{{"app":"app:portfolio","process":"work"}},"on":["machine:web","machine:box"],"replicas":3}},{{"thing":{{"app":"app:portfolio","process":"web"}},"on":"machine:web"}},
                 {{"thing":"instance:main","on":"machine:box"}},{{"thing":"container:search","on":"machine:box"}},{{"thing":"daemon:sync","on":"machine:web"}}]}}]}}"#,
        env!("CARGO_PKG_VERSION"),
        "8".repeat(64),
    );
    let document = decoded(document.as_bytes())?;
    let environment = document.environments.first().ok_or("the document holds its environment")?;
    let mut placement = placed(&document, environment).map_err(|refusals| refusals.first().clone())?;
    placement.resources.instances.reverse();
    let plan = Plan::Placed(placement);
    let text = concat!(
        "container search: on box\n",
        "daemon sync: on web\n",
        "instance main: on box\n",
        "instance object-storage: at cloudflare.r2\n",
        "instance traefik: on box\n",
        "instance traefik: on web\n",
        "process portfolio.web: on web (1)\n",
        "process portfolio.work: on box (2), web (1)\n",
    );
    assert_eq!(plan.to_string(), text, "each thing on its machine, the bucket at its vendor's form, the proxy where the route lands, each process's replicas");
    let rows = json!({ "placed": [
        { "thing": "container", "name": "search", "on": "box" },
        { "thing": "daemon", "name": "sync", "on": "web" },
        { "thing": "instance", "name": "main", "on": "box" },
        { "thing": "instance", "name": "object-storage", "at": "cloudflare.r2" },
        { "thing": "instance", "name": "traefik", "on": "box" },
        { "thing": "instance", "name": "traefik", "on": "web" },
        { "thing": "process", "name": "portfolio.web", "on": { "web": 1 } },
        { "thing": "process", "name": "portfolio.work", "on": { "box": 2, "web": 1 } },
    ] });
    assert_eq!(serde_json::to_value(&plan)?, rows, "the same rows as JSON");
    Ok(())
}

#[test]
fn a_planned_restart_of_a_running_guest_names_each_container_it_stops_before_the_engine_s_rows() -> serde_json::Result<()> {
    let restart = Guest::Made { running: true, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) };
    let restarted = vec!["zirbana.tools.local.cache".to_owned(), "builder".to_owned()];
    let plan = Plan::Local { guest: Some(restart), restarted, install: installed_as_written(), containers: Some(Steps::default()), daemons: Vec::new() };
    assert_eq!(
        plan.to_string(),
        format!("guest: restart\ncontainer zirbana.tools.local.cache: restart\ncontainer builder: restart\n{UNCHANGED}"),
        "each running container the restart stops, of any project, named under the guest's line"
    );
    let rows = json!([{ "thing": "container", "name": "zirbana.tools.local.cache", "change": "restart" }, { "thing": "container", "name": "builder", "change": "restart" }]);
    assert_eq!(
        serde_json::to_value(&plan)?,
        json!({ "engine": unchanged_rows(), "restarted": rows, "guest": "restart", "containers": [], "daemons": [] }),
        "each container the restart stops, as JSON rows"
    );
    Ok(())
}
