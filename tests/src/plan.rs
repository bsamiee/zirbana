//! What `zirbana plan` prints of a plan, as text and as JSON, with no Docker, no supervisor, and no guest.
//!
//! Written from decisions [210], [399], [400], [405], [424], [425], [429], [488], and [490] of `DESIGN.md` section 16 and the commands of
//! `SHAPE.md` section 04. The interface these tests call, in `zirbana_planner::plan`:
//! - `Plan::Local { guest: Option<Guest>, restarted: Vec<String>, install: Install, containers: Option<Steps>, daemons: Vec<supervisor::Change>
//!   }`: what one `plan` or `apply` of `local` does, in the order `apply` carries it out, its guest on a Mac alone with each container its
//!   planned restart stops (decision [515]), and its containers none while Docker does not answer, implementing `Display` and
//!   `serde::Serialize`
//! - `Install { version, differs, timer }` and `installed(version, differs, timer, held, loaded)`: the engine's own copy of `version`, written
//!   where the copy on disk holds other bytes than the running engine, then the change of the `tend` timer, from the files `timer` renders, the
//!   bytes the driver read at those paths, and whether the timer is loaded, none where no supervisor of its scope runs (decision [488])
//! - `Plan::Placed(Placement)`: a named environment as `zirbana_resolver::placed` places it, each thing on its machines or at its vendor's form
//!
//! The form of each line is the slice's own, since no decision states one: the guest's line `guest: <change>` first, with `container <name>:
//! restart` for each container its restart stops, then the engine's own copy as
//! `engine <version>: <change>` and its timer as `timer zirbana.tend: <change>`, then one line per change of the containers in the order of their
//! steps, or the line `containers: planned once Docker answers`, then one line per change of the daemons, each `<thing> <name>: <change>`, and a
//! change left as it is prints `unchanged`. JSON holds the same rows under `guest`, `restarted`, `engine`, `containers`, and `daemons`, each row an object of
//! `thing`, `name`, and `change`, and `null` for a guest of no Mac and for containers no plan reached. A placed environment
//! prints one line per thing, `<thing> <name>: on <machine>`, a process's `on <machine> (<replicas>), ...` over each machine it runs on, or
//! `<thing> <name>: at <form>`, a writer's instance by its name and a derived one by its category, a process as `<app>.<process>`, in the order
//! of things, then of names, and JSON holds the rows under `placed`, each with `on` or `at` in place of `change`, a process's `on` an object of
//! each machine's replicas.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_document::{Scope, decoded};
use zirbana_planner::docker::{self, Steps, Wanted};
use zirbana_planner::guest::Guest;
use zirbana_planner::plan::{Install, Plan, installed};
use zirbana_planner::supervisor;
use zirbana_resolver::placed;

/// A change of a daemon of this name in a scope, which no line prints.
fn change(name: &str, scope: Scope, act: supervisor::Act) -> supervisor::Change { supervisor::Change { name: name.to_owned(), scope, act, upload: None } }

/// The files of a daemon's change, which no line prints.
fn files() -> BTreeMap<PathBuf, Vec<u8>> { BTreeMap::from([(PathBuf::from("/home/ada/Library/LaunchAgents/zirbana.tools.local.sync.plist"), b"<plist/>".to_vec())]) }

/// An engine 1.4.2 whose copy and timer this computer holds as `apply` writes them.
fn installed_as_written() -> Install { Install { version: "1.4.2".to_owned(), differs: false, timer: change("zirbana.tend", Scope::User, supervisor::Act::Unchanged) } }

/// The two lines of an engine 1.4.2 whose copy and timer are unchanged.
const UNCHANGED: &str = "engine 1.4.2: unchanged\ntimer zirbana.tend: unchanged\n";

/// The same two rows as JSON.
fn unchanged_rows() -> serde_json::Value { json!([{ "thing": "engine", "name": "1.4.2", "change": "unchanged" }, { "thing": "timer", "name": "zirbana.tend", "change": "unchanged" }]) }

#[rstest]
#[case::never_made(Guest::Make, "start")]
// Decision 208: a stopped guest at its file is started.
#[case::stopped(Guest::Made { running: false, edits: None }, "start")]
// Decisions 210 and 440: a stopped guest its file differs from is edited and started, which the plan names a restart.
#[case::stopped_at_another_size(Guest::Made { running: false, edits: Some(nev![".memory = \"2147483648\"".to_owned()]) }, "restart")]
fn a_plan_on_a_mac_whose_guest_does_not_run_starts_it_and_plans_its_containers_once_it_runs(#[case] guest: Guest, #[case] act: &str) -> serde_json::Result<()> {
    let install = Install { version: "1.4.2".to_owned(), differs: true, timer: change("zirbana.tend", Scope::User, supervisor::Act::Load(files())) };
    let plan = Plan::Local { guest: Some(guest), restarted: Vec::new(), install, containers: None, daemons: vec![change("zirbana.tools.local.sync", Scope::User, supervisor::Act::Load(files()))] };
    assert_eq!(
        plan.to_string(),
        format!("guest: {act}\nengine 1.4.2: write\ntimer zirbana.tend: load\ncontainers: planned once Docker answers\ndaemon zirbana.tools.local.sync: load\n"),
        "decisions 424 and 488: the guest's {act}, the engine's copy written and its timer loaded, no container planned while Docker does not answer, and the daemon's load"
    );
    let engine = json!([{ "thing": "engine", "name": "1.4.2", "change": "write" }, { "thing": "timer", "name": "zirbana.tend", "change": "load" }]);
    assert_eq!(
        serde_json::to_value(&plan)?,
        json!({ "engine": engine, "restarted": [], "guest": act, "containers": null, "daemons": [{ "thing": "daemon", "name": "zirbana.tools.local.sync", "change": "load" }] }),
        "decision 424: the same rows as JSON"
    );
    Ok(())
}

#[test]
fn each_change_prints_its_thing_its_name_and_what_it_does_in_the_order_apply_takes() -> serde_json::Result<()> {
    // A part's image of this repository, by its repositories in order and then a build (decision 482), whose Dockerfile no line prints.
    const GHCR: &str = "ghcr.io/bsamiee/zirbana-postgres:19";
    const MEMBER: &str = "sha256:1696a35cb6fb47c87d29b1af9a4f087204d7e6ac915a2fa6b860d975ff9f9973";
    // A wanted container of this name, whose body no line prints.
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
        "image ghcr.io/bsamiee/zirbana-postgres:19@sha256:1696a35cb6fb47c87d29b1af9a4f087204d7e6ac915a2fa6b860d975ff9f9973, ",
        "docker.io/bsamiee/zirbana-postgres:19@sha256:1696a35cb6fb47c87d29b1af9a4f087204d7e6ac915a2fa6b860d975ff9f9973, ",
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
    assert_eq!(plan.to_string(), text, "decisions 399, 400, 405, 457, 460, and 482: a computer with no guest prints no guest's line, and every change in the order of its steps");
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
    assert_eq!(serde_json::to_value(&plan)?, rows, "decision 424: the same rows as JSON");
    Ok(())
}

#[rstest]
#[case::unchanged(Guest::Made { running: true, edits: None }, "unchanged")]
// Decisions 210 and 429: a stated size the guest lacks, or another release, restarts it.
#[case::restart(Guest::Made { running: true, edits: Some(nev![".cpus = 4".to_owned()]) }, "restart")]
fn a_running_guest_prints_what_it_needs_beside_containers_planned_against_it(#[case] guest: Guest, #[case] change: &str) -> serde_json::Result<()> {
    let plan = Plan::Local { guest: Some(guest.clone()), restarted: Vec::new(), install: installed_as_written(), containers: Some(Steps::default()), daemons: Vec::new() };
    assert_eq!(plan.to_string(), format!("guest: {change}\n{UNCHANGED}"), "{guest:?}: the guest's line before the engine's, with no container or daemon to change");
    assert_eq!(serde_json::to_value(&plan)?, json!({ "engine": unchanged_rows(), "restarted": [], "guest": change, "containers": [], "daemons": [] }), "{guest:?}");
    Ok(())
}

/// Decision 208 and `SHAPE.md` section 04: a plan installs and starts nothing, so on Linux a Docker whose socket is absent plans no container.
#[test]
fn a_plan_on_linux_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> serde_json::Result<()> {
    let plan = Plan::Local { guest: None, restarted: Vec::new(), install: installed_as_written(), containers: None, daemons: Vec::new() };
    assert_eq!(
        (plan.to_string(), serde_json::to_value(&plan)?),
        (format!("{UNCHANGED}containers: planned once Docker answers\n"), json!({ "engine": unchanged_rows(), "restarted": [], "guest": null, "containers": null, "daemons": [] })),
        "no guest's line"
    );
    Ok(())
}

#[test]
fn a_plan_of_nothing_on_a_computer_with_no_guest_prints_the_engine_alone() -> serde_json::Result<()> {
    let plan = Plan::Local { guest: None, restarted: Vec::new(), install: installed_as_written(), containers: Some(Steps::default()), daemons: Vec::new() };
    assert_eq!(
        (plan.to_string(), serde_json::to_value(&plan)?),
        (UNCHANGED.to_owned(), json!({ "engine": unchanged_rows(), "restarted": [], "guest": null, "containers": [], "daemons": [] })),
        "the engine's two lines, and empty rows of everything else"
    );
    Ok(())
}

// --- [INSTALL]

/// The two files of a timer at a path of `apply`'s, and the bytes a driver read there.
fn timer_files(bytes: &[u8]) -> BTreeMap<PathBuf, Vec<u8>> {
    BTreeMap::from([
        (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tend.service"), b"[Service]\n".to_vec()),
        (PathBuf::from("/home/dev/.config/systemd/user/zirbana.tend.timer"), bytes.to_vec()),
    ])
}

/// Decision 488: the timer is loaded where it is not, reloaded where it is and its files hold other bytes, and left where neither holds, whatever
/// its copy, whose difference the driver reads; where no supervisor of its scope runs, as a Linux computer with no user manager, its files are
/// written where they differ and nothing is loaded (open row [195]).
#[rstest]
#[case::first_install(true, BTreeMap::new(), Some(false), supervisor::Act::Load(timer_files(b"[Timer]\n")))]
#[case::unloaded_with_its_files_written(false, timer_files(b"[Timer]\n"), Some(false), supervisor::Act::Load(timer_files(b"[Timer]\n")))]
#[case::loaded_with_its_files_written(false, timer_files(b"[Timer]\n"), Some(true), supervisor::Act::Unchanged)]
// A file of other bytes, as a release naming another copy writes, reloads the loaded timer, and one file absent differs alike.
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
    let install = installed("1.4.2", differs, timer_files(b"[Timer]\n"), &held, loaded);
    assert_eq!(
        install,
        Install { version: "1.4.2".to_owned(), differs, timer: change("zirbana.tend", Scope::User, act) },
        "decision 488: copy differs {differs}, timer loaded {loaded:?}, held {:?}",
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
    assert_eq!((plan.to_string(), serde_json::to_value(&plan)?), (text.to_owned(), json!({ "engine": engine, "restarted": [], "guest": null, "containers": [], "daemons": [] })), "decision 488");
    Ok(())
}

/// Each thing a named environment runs, on the machine its field, its environment's `on`, or its instance row names, a bucket at the vendor form
/// `forms` names, the reverse proxy on each machine a route lands on (decision 529), and each process on each machine with its replicas there,
/// the total of `work` over its two place rows (decision 527), as one line each (decision 490), in an order of their own whatever order the
/// resolver gives the two proxies.
#[test]
fn a_named_environment_prints_where_each_thing_runs() -> Result<(), Box<dyn core::error::Error>> {
    let document = format!(
        r#"{{"schema":"{}","backend":"studio","account":{{"secrets":{{"doppler.project":{{"name":"studio"}}}},"store":{{"backblaze.b2":{{"bucket":"studio-state"}}}},"network":"tailscale.tailnet",
        "zones":[{{"cloudflare.zone":{{"id":"zone:example.com"}}}}]}},
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"files":{{"bucket":{{}}}}}},
        "processes":{{"web":{{"port":3000}},"work":{{"replicas":3}}}}}}],
        "environments":[{{"id":"environment:production","on":"machine:web","forms":["cloudflare.r2"],
        "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
        "instances":[{{"part":"postgres","id":"instance:main","on":"machine:box"}}],
        "containers":[{{"id":"container:search","image":"busybox@sha256:{}","port":8080,"on":"machine:box"}}],
        "routes":[{{"zone":"zone:example.com","target":"container:search","subdomain":"search"}}],
        "daemons":[{{"id":"daemon:sync","command":["sync"]}}],
        "place":[{{"process":{{"app":"app:portfolio","process":"work"}},"machine":"machine:web"}},{{"process":{{"app":"app:portfolio","process":"work"}},"machine":"machine:box"}}]}}]}}"#,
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
        "instance reverse-proxy: on box\n",
        "instance reverse-proxy: on web\n",
        "process portfolio.web: on web (1)\n",
        "process portfolio.work: on box (2), web (1)\n",
    );
    assert_eq!(plan.to_string(), text, "decision 490: each thing on its machine, the bucket at its vendor's form, the proxy where the route lands, each process's replicas");
    let rows = json!({ "placed": [
        { "thing": "container", "name": "search", "on": "box" },
        { "thing": "daemon", "name": "sync", "on": "web" },
        { "thing": "instance", "name": "main", "on": "box" },
        { "thing": "instance", "name": "object-storage", "at": "cloudflare.r2" },
        { "thing": "instance", "name": "reverse-proxy", "on": "box" },
        { "thing": "instance", "name": "reverse-proxy", "on": "web" },
        { "thing": "process", "name": "portfolio.web", "on": { "web": 1 } },
        { "thing": "process", "name": "portfolio.work", "on": { "box": 2, "web": 1 } },
    ] });
    assert_eq!(serde_json::to_value(&plan)?, rows, "decision 424: the same rows as JSON");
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
        "decision 515: each running container the restart stops, of any project, named under the guest's line"
    );
    let rows = json!([{ "thing": "container", "name": "zirbana.tools.local.cache", "change": "restart" }, { "thing": "container", "name": "builder", "change": "restart" }]);
    assert_eq!(serde_json::to_value(&plan)?, json!({ "engine": unchanged_rows(), "restarted": rows, "guest": "restart", "containers": [], "daemons": [] }), "decision 515");
    Ok(())
}
