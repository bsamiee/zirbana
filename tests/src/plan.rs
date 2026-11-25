//! What `zirbana plan` prints of a plan, as text and as JSON, with no Docker, no supervisor, and no guest.
//!
//! Written from decisions [210], [399], [400], [405], [424], [425], [429], and [490] of `DESIGN.md` section 16 and the commands of `SHAPE.md`
//! section 04. The interface these tests call, in `zirbana_planner::plan`:
//! - `Plan::Local { guest: Option<Guest>, containers: Option<Steps>, daemons: Vec<supervisor::Change> }`: what one `plan` or `apply` of `local`
//!   does, in the order `apply` carries it out, its guest on a Mac alone and its containers none while Docker does not answer, implementing
//!   `Display` and `serde::Serialize`
//! - `Plan::Placed(Placement)`: a named environment as `zirbana_resolver::placed` places it, each thing on its machines or at its vendor's form
//!
//! The form of each line is the slice's own, since no decision states one: the guest's line `guest: <change>` first, then one line per change of the
//! containers in the order of their steps, or the line `containers: planned once Docker answers`, then one line per change of the daemons, each
//! `<thing> <name>: <change>`, and a change left as it is prints `unchanged`. JSON holds the same rows under `guest`, `containers`, and `daemons`,
//! each row an object of `thing`, `name`, and `change`, and `null` for a guest of no Mac and for containers no plan reached. A placed environment
//! prints one line per thing, `<thing> <name>: on <machine>, ...` or `<thing> <name>: at <form>`, a writer's instance by its name and a derived
//! one by its category, a process as `<app>.<process>`, in the order of things, then of names, and JSON holds the rows under `placed`, each with
//! `on` or `at` in place of `change`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest};
use rstest::rstest;
use serde_json::json;
use zirbana_document::{Scope, decoded};
use zirbana_planner::colima::Guest;
use zirbana_planner::docker::{self, Steps, Wanted};
use zirbana_planner::plan::Plan;
use zirbana_planner::supervisor;
use zirbana_resolver::placed;

/// A change of a daemon of this name in a scope, which no line prints.
fn change(name: &str, scope: Scope, act: supervisor::Act) -> supervisor::Change { supervisor::Change { name: name.to_owned(), scope, act } }

/// The files of a daemon's change, which no line prints.
fn files() -> BTreeMap<PathBuf, Vec<u8>> { BTreeMap::from([(PathBuf::from("/home/ada/Library/LaunchAgents/zirbana.tools.local.sync.plist"), b"<plist/>".to_vec())]) }

#[test]
fn a_first_plan_on_a_mac_starts_the_guest_and_plans_its_containers_once_it_runs() -> serde_json::Result<()> {
    let plan = Plan::Local { guest: Some(Guest::Start), containers: None, daemons: vec![change("zirbana.tools.local.sync", Scope::User, supervisor::Act::Load(files()))] };
    assert_eq!(
        plan.to_string(),
        "guest: start\ncontainers: planned once Docker answers\ndaemon zirbana.tools.local.sync: load\n",
        "decision 424: the guest's start, no container planned while Docker does not answer, and the daemon's load"
    );
    assert_eq!(
        serde_json::to_value(&plan)?,
        json!({ "guest": "start", "containers": null, "daemons": [{ "thing": "daemon", "name": "zirbana.tools.local.sync", "change": "load" }] }),
        "decision 424: the same rows as JSON"
    );
    Ok(())
}

#[test]
fn each_change_prints_its_thing_its_name_and_what_it_does_in_the_order_apply_takes() -> serde_json::Result<()> {
    // A wanted container of this name, whose body no line prints.
    let wanted = |name: &str| Wanted { name: name.to_owned(), body: ContainerCreateBody::default(), started: true, helper: None };
    let network = NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() };
    let containers = Steps {
        prepared: vec![
            docker::Change::Pull { image: "busybox:1.37.0".to_owned(), digest: format!("sha256:{}", "7".repeat(64)) },
            docker::Change::CreateNetwork(network),
            docker::Change::Remove { name: "zirbana.tools.local.old".to_owned() },
        ],
        wanted: vec![
            docker::Change::Create(wanted("zirbana.tools.local.search")),
            docker::Change::Recreate(wanted("zirbana.tools.local.cache")),
            docker::Change::Update { name: "zirbana.tools.local.queue".to_owned(), body: ContainerUpdateBody::default() },
            docker::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
        ],
        cleared: vec![docker::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned() }],
    };
    let daemons = vec![
        change("zirbana.tools.local.sync", Scope::System, supervisor::Act::Remove(BTreeSet::from([PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")]))),
        change("zirbana.tools.local.sync", Scope::User, supervisor::Act::Load(files())),
        change("zirbana.tools.local.relay", Scope::User, supervisor::Act::Reload(files())),
        change("zirbana.tools.local.backfill", Scope::User, supervisor::Act::Write(files())),
        change("zirbana.tools.local.exporter", Scope::User, supervisor::Act::Unchanged),
    ];
    let plan = Plan::Local { guest: None, containers: Some(containers), daemons };
    let text = concat!(
        "image busybox:1.37.0: pull\n",
        "network zirbana.tools.local: create\n",
        "container zirbana.tools.local.old: remove\n",
        "container zirbana.tools.local.search: create\n",
        "container zirbana.tools.local.cache: recreate\n",
        "container zirbana.tools.local.queue: update\n",
        "container zirbana.tools.local.mail: unchanged\n",
        "network zirbana.tools.other: remove\n",
        "daemon zirbana.tools.local.sync: remove\n",
        "daemon zirbana.tools.local.sync: load\n",
        "daemon zirbana.tools.local.relay: reload\n",
        "daemon zirbana.tools.local.backfill: write\n",
        "daemon zirbana.tools.local.exporter: unchanged\n",
    );
    assert_eq!(plan.to_string(), text, "decisions 399, 400, and 405: a computer with no guest prints no guest's line, and every change in the order of its steps");
    let row = |thing: &str, name: &str, change: &str| json!({ "thing": thing, "name": name, "change": change });
    let rows = json!({
        "guest": null,
        "containers": [
            row("image", "busybox:1.37.0", "pull"),
            row("network", "zirbana.tools.local", "create"),
            row("container", "zirbana.tools.local.old", "remove"),
            row("container", "zirbana.tools.local.search", "create"),
            row("container", "zirbana.tools.local.cache", "recreate"),
            row("container", "zirbana.tools.local.queue", "update"),
            row("container", "zirbana.tools.local.mail", "unchanged"),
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
#[case::unchanged(Guest::Unchanged, "unchanged")]
// Decision 210: a stated size the guest lacks restarts it.
#[case::restart(Guest::Restart, "restart")]
// Decision 429: a guest whose Docker refuses the engine's API version is replaced.
#[case::replace(Guest::Replace, "replace")]
fn a_running_guest_prints_what_it_needs_beside_containers_planned_against_it(#[case] guest: Guest, #[case] change: &str) -> serde_json::Result<()> {
    let plan = Plan::Local { guest: Some(guest), containers: Some(Steps::default()), daemons: Vec::new() };
    assert_eq!(plan.to_string(), format!("guest: {change}\n"), "{guest:?}: the guest's line alone, with no container or daemon to change");
    assert_eq!(serde_json::to_value(&plan)?, json!({ "guest": change, "containers": [], "daemons": [] }), "{guest:?}");
    Ok(())
}

/// Decision 208 and `SHAPE.md` section 04: a plan installs and starts nothing, so on Linux a Docker whose socket is absent plans no container.
#[test]
fn a_plan_on_linux_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> serde_json::Result<()> {
    let plan = Plan::Local { guest: None, containers: None, daemons: Vec::new() };
    assert_eq!(
        (plan.to_string(), serde_json::to_value(&plan)?),
        ("containers: planned once Docker answers\n".to_owned(), json!({ "guest": null, "containers": null, "daemons": [] })),
        "no guest's line"
    );
    Ok(())
}

#[test]
fn a_plan_of_nothing_on_a_computer_with_no_guest_prints_nothing() -> serde_json::Result<()> {
    let plan = Plan::Local { guest: None, containers: Some(Steps::default()), daemons: Vec::new() };
    assert_eq!((plan.to_string(), serde_json::to_value(&plan)?), (String::new(), json!({ "guest": null, "containers": [], "daemons": [] })), "no line, and empty rows");
    Ok(())
}

/// Each thing a named environment runs, on the machine its field, its environment's `on`, or its instance row names, and a bucket at the vendor
/// form `forms` names, as one line each (decision 490).
#[test]
fn a_named_environment_prints_where_each_thing_runs() -> Result<(), Box<dyn core::error::Error>> {
    let document = format!(
        r#"{{"schema":"{}","backend":"studio","account":{{"secrets":{{"doppler.project":{{"name":"studio"}}}},"store":{{"backblaze.b2":{{"bucket":"studio-state"}}}},"network":"tailscale.tailnet"}},
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"files":{{"bucket":{{}}}}}},
        "processes":{{"web":{{"port":3000}},"work":{{}}}}}}],
        "environments":[{{"id":"environment:production","on":"machine:web","forms":["cloudflare.r2"],
        "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
        "instances":[{{"part":"postgres","id":"instance:main","on":"machine:box"}}],
        "containers":[{{"id":"container:search","image":"busybox@sha256:{}","on":"machine:box"}}],
        "daemons":[{{"id":"daemon:sync","command":["sync"]}}]}}]}}"#,
        env!("CARGO_PKG_VERSION"),
        "8".repeat(64),
    );
    let document = decoded(document.as_bytes())?;
    let environment = document.environments.first().ok_or("the document holds its environment")?;
    let plan = Plan::Placed(placed(&document, environment).map_err(|refusals| refusals.first().clone())?);
    let text = concat!(
        "container search: on box\n",
        "daemon sync: on web\n",
        "instance main: on box\n",
        "instance object-storage: at cloudflare.r2\n",
        "process portfolio.web: on web\n",
        "process portfolio.work: on web\n",
    );
    assert_eq!(plan.to_string(), text, "decision 490: each thing on its machine, the bucket at its vendor's form");
    let rows = json!({ "placed": [
        { "thing": "container", "name": "search", "on": ["box"] },
        { "thing": "daemon", "name": "sync", "on": ["web"] },
        { "thing": "instance", "name": "main", "on": ["box"] },
        { "thing": "instance", "name": "object-storage", "at": "cloudflare.r2" },
        { "thing": "process", "name": "portfolio.web", "on": ["web"] },
        { "thing": "process", "name": "portfolio.work", "on": ["web"] },
    ] });
    assert_eq!(serde_json::to_value(&plan)?, rows, "decision 424: the same rows as JSON");
    Ok(())
}
