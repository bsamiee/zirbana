//! The resolver over each named environment: the form each category takes, the machine each thing lands on, each default a writer leaves to
//! what a thing is and where it runs, each route derived, and every refusal planning makes of them.

use core::num::{NonZero, TryFromIntError};
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec, nebts, nev};
use rstest::rstest;
use zirbana_catalog::{Category, Member};
use zirbana_document::{Binary, CommandLine, Container, Daemon, Document, Limits, Logs, Program, Route, Scope, Target};
use zirbana_resolver::{Form, Instance, Keep, Placed, Placement, Resources, Run, Share, ShareKind, placed};
use zirbana_types::{
    Attempts, By, Domain, Duration, Field, Form as Vendor, HttpProbe, Id, Kind, Lifetime, Name, Owner, ProcessReference, Ready, Refusal, Restart, Row, Size, Start, Stop, Subject, Supervisor, ZoneId,
};

use crate::document::{assert_refusals, checked, thing};

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Count(#[from] TryFromIntError),
    #[error("a case runs a process on no machine")]
    Unplaced,
}

/// What a test returns: nothing, or the first fault of its own arrangement.
type Outcome = Result<(), Failure>;

/// What planning a document's text places in each environment, or every refusal of its check or of its placing.
type Planned = Result<BTreeMap<Id<{ Kind::Environment }>, Placement>, NEVec<Refusal>>;

/// Each environment of a document placed, or every refusal of every environment joined, each environment giving its own.
fn every(document: &Document) -> Planned {
    let outcomes = document.environments.iter().map(|environment| placed(document, environment).map(|placement| (environment.id.clone(), placement))).collect::<Vec<_>>();
    let refused = outcomes.iter().filter_map(|outcome| outcome.as_ref().err()).flatten().cloned().collect();
    NEVec::try_from_vec(refused).map_or_else(|| Ok(outcomes.into_iter().flatten().collect()), Err)
}

/// What planning a document's text gives, each list in one order, since no line orders resources, processes, shares, or routes.
fn planned(text: &str) -> Result<Planned, serde_path_to_error::Error<serde_json::Error>> {
    let settled = |Placement { resources: Resources { mut containers, mut daemons, instances }, mut processes, mut routes }: Placement| {
        containers.sort_by(|one, other| one.id.cmp(&other.id));
        daemons.sort_by(|one, other| one.id.cmp(&other.id));
        let mut instances = instances
            .into_iter()
            .map(|Instance { category, mut shares, placed }| {
                shares.sort();
                Instance { category, shares, placed }
            })
            .collect::<Vec<_>>();
        // Two derived instances of one category, a reverse proxy's on each of two machines among them, part by their machines.
        instances.sort_by_cached_key(|Instance { category, shares: _, placed: Placed { id, form } }| {
            let on = match form {
                Form::Machine { member: _, on, keep: _ } => Some(on.clone()),
                Form::Vendor(_) => None,
            };
            (*category, id.clone(), on)
        });
        processes.sort_by(|one, other| one.process.cmp(&other.process));
        routes.sort_by_cached_key(|route| (route.subdomain.clone(), route.path.clone()));
        Placement { resources: Resources { containers, daemons, instances }, processes, routes }
    };
    checked(text).map(|checked| checked.and_then(|document| every(&document)).map(|placed| placed.into_iter().map(|(id, placement)| (id, settled(placement))).collect()))
}

/// A process of an app.
fn process(app: &str, name: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: Id { name: Name::try_new(app)? }, process: Name::try_new(name)? }) }

/// The request of an app under a key, as a refusal names it.
fn request(app: &str, key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: key.parse()? })) }

/// A field its subject holds that planning refuses.
const fn unhonored(subject: Subject, field: Field, by: By) -> Refusal { Refusal::Unhonored { subject, field, by } }

/// How a thing is kept that states no `keep`, by its start and restart: ready once started, stopped within 10 seconds (DESIGN 08.2 rows 03 to 05).
fn kept(start: Start, restart: Restart) -> Result<Keep, Refusal> {
    Ok(Keep { start, restart, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: Duration::try_from(10.seconds())? } })
}

/// A part self-hosted in a container, and an app process, are kept at boot, always (DESIGN 08.2 kept things 05 and 06).
fn always() -> Result<Keep, Refusal> { kept(Start::Boot, Restart::Always) }

/// Replicas of a process on each machine named, as a run holds them.
fn spread(counts: &[(&str, usize)]) -> Result<NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>, Failure> {
    let counts = counts.iter().map(|(machine, count)| Ok((Id { name: Name::try_new(*machine)? }, NonZero::try_from(*count)?))).collect::<Result<_, Failure>>()?;
    NEBTreeMap::try_from_map(counts).ok_or(Failure::Unplaced)
}

/// The reverse proxy instance on a machine: Traefik, the category's default, derived and kept as a part is (DESIGN 06.3, decision 529).
fn proxy(machine: &str) -> Result<Instance<Placed>, Refusal> {
    Ok(Instance {
        category: Category::ReverseProxy,
        shares: Vec::new(),
        placed: Placed { id: None, form: Form::Machine { member: Member::Traefik, on: Id { name: Name::try_new(machine)? }, keep: always()? } },
    })
}

/// One environment placing these resources, processes, and routes.
fn only(name: &str, resources: Resources<Id<{ Kind::Machine }>, Placed>, processes: Vec<Run>, routes: Vec<Route>) -> Result<Planned, Refusal> {
    Ok(Ok(BTreeMap::from([(Id { name: Name::try_new(name)? }, Placement { resources, processes, routes })])))
}

/// One environment placing nothing.
fn empty(name: &str) -> Result<Planned, Refusal> { only(name, Resources { containers: Vec::new(), daemons: Vec::new(), instances: Vec::new() }, Vec::new(), Vec::new()) }

/// Asserts that planning a document's text refuses each of `want` and nothing else, in any order.
#[track_caller]
fn assert_planned_refuses(text: &str, want: &[Refusal], context: &str) { assert_refusals(text, |text| checked(text).map(|checked| checked.and_then(|document| every(&document))), want, context); }

/// A backend `studio` on a tailnet with its state on B2 and its secrets at Doppler, these apps, and one environment `production` under `zone`, a
/// zone's field or none, of these fields.
fn document(zone: &str, apps: &str, fields: &str) -> String {
    format!(
        r#"{{"schema":"<version>","backend":"studio","network":"tailscale.tailnet","forms":["backblaze.b2","doppler.project"],
        "apps":[{apps}],"environments":[{{"id":"environment:production"{zone}{fields}}}]}}"#
    )
}

/// The app `portfolio` on a bare node source, stating these fields after its source.
fn portfolio(fields: &str) -> String { format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}{fields}}}"#) }

/// Machines `web` and `box`, owned, of an environment.
const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;

/// The machine `web`, owned, alone in an environment.
const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

/// The environment's zone (decision 627).
const ZONE: &str = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}}"#;

/// Processes `web` on a port and `work` on none.
const WORK: &str = r#"{"web":{"port":3000},"work":{}}"#;

/// Place rows of these things, each its document form, on these machines by name.
fn placing(rows: &[(&str, &str)]) -> String {
    let rows = rows.iter().map(|(thing, machine)| format!(r#"{{"thing":{thing},"on":"machine:{machine}"}}"#)).collect::<Vec<_>>().join(",");
    format!(r#","place":[{rows}]"#)
}

/// A process of `portfolio`, `resize`, or `docs` as a place row's thing writes it.
fn row_of(app: &str, process: &str) -> String { format!(r#"{{"app":"app:{app}","process":"{process}"}}"#) }

// --- [GOLDEN]

/// Decision 166: an environment of no machine places nothing where nothing needs a machine, and decision 109 derives no instance where no app
/// requests a share.
#[test]
fn bare_golden_places_nothing() -> Outcome {
    assert_eq!(planned(include_str!("../fixtures/environment-bare/document.json"))?, empty("production")?, "the bare golden");
    Ok(())
}

/// SHAPE 03.5: an environment of no app, container, or daemon places nothing on its one machine.
#[test]
fn owned_golden_places_nothing_on_its_one_machine() -> Outcome {
    assert_eq!(planned(include_str!("../fixtures/environment-owned/document.json"))?, empty("home")?, "the owned golden");
    Ok(())
}

/// The production golden: each thing on its place row's machine, a daemon under system scope starting at boot (DESIGN 08.3 row 03, open row 121),
/// the queue `uploads` on `jobs`, whose `serves` names it, and `main` holding no share, three replicas of `work` of `portfolio` over `web` and `box`
/// (decision 623), its four routes as stated, the first two under the label `live`, and a reverse proxy of Traefik on `web` and on `box`, where
/// those routes land (decision 529). `jobs` and the processes no row places are refused by name over two machines, until slice [04] of phase [R]
/// places what no row does (decision 630).
#[test]
fn production_golden_places_each_thing_its_rows_place_and_refuses_the_rest() -> Outcome {
    // A named queue sits in its receiver's database, so `jobs` serves the app alone here (decision 559).
    let placed_rows = include_str!("../fixtures/environment-production/document.json").replace(r#", { "queue": { "name": "uploads", "retention": "7d" } }"#, "").replace(
        r#"{ "thing": "identity" }"#,
        concat!(
            r#"{ "thing": "instance:jobs", "on": "machine:web" }, { "thing": { "app": "app:portfolio", "process": "web" }, "on": "machine:web" }, "#,
            r#"{ "thing": { "app": "app:resize", "process": "work" }, "on": "machine:web" }"#
        ),
    );
    let (web, on_box) = (Id { name: Name::try_new("web")? }, Id { name: Name::try_new("box")? });
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: None,
        env: BTreeMap::new(),
        lifetime: Lifetime::Stable,
        keep: Keep { ready: Some(Ready::Http(HttpProbe { http: "/health".parse()?, within: Duration::try_from(1.minute())? })), ..always()? },
        port: NonZero::new(8080),
        on: on_box.clone(),
    };
    let exporter = Daemon {
        id: Id { name: Name::try_new("exporter")? },
        command: CommandLine { program: Program::Bare("exporter".to_owned()), arguments: Vec::new() },
        binary: Binary::File("./bin/exporter".to_owned()),
        scope: Scope::System,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: Limits { memory: None, cpus: None, files: None },
        after: BTreeSet::new(),
        logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }) },
        keep: Keep { start: Start::Boot, ready: Some(Ready::Http(HttpProbe { http: ":9100/metrics".parse()?, within: Duration::try_from(30.seconds())? })), ..always()? },
        on: on_box.clone(),
    };
    let postgres = |on: &Id<{ Kind::Machine }>| -> Result<Form, Refusal> { Ok(Form::Machine { member: Member::Postgres, on: on.clone(), keep: always()? }) };
    let instances = vec![
        (Category::RelationalDatabase, Some(Id { name: Name::try_new("jobs")? }), postgres(&web)?),
        (Category::RelationalDatabase, Some(Id { name: Name::try_new("main")? }), postgres(&on_box)?),
        (Category::ReverseProxy, None, proxy("box")?.placed.form),
        (Category::ReverseProxy, None, proxy("web")?.placed.form),
    ];
    let processes = vec![
        Run { process: process("portfolio", "web")?, on: spread(&[("web", 1)])?, keep: always()? },
        Run { process: process("portfolio", "work")?, on: spread(&[("box", 2), ("web", 1)])?, keep: always()? },
        Run { process: process("resize", "work")?, on: spread(&[("web", 1)])?, keep: always()? },
    ];
    let placed = planned(&placed_rows)?.map(|placed| {
        let placed = placed.into_values().map(|Placement { resources: Resources { containers, daemons, instances: held }, processes: runs, routes: _ }| {
            (containers, daemons, held.into_iter().map(|Instance { category, shares: _, placed: Placed { id, form } }| (category, id, form)).collect::<Vec<_>>(), runs)
        });
        placed.collect::<Vec<_>>()
    });
    assert_eq!(placed, Ok(vec![(vec![search], vec![exporter], instances, processes)]), "the production golden, each thing placed by a row");
    Ok(())
}

/// Decision 156: a stated `'cluster'` is refused until the cluster step, and the fleet golden states no `servers`, which are derived (decision 637).
#[test]
fn fleet_golden_is_refused_for_its_cluster() -> Outcome {
    assert_eq!(planned(include_str!("../fixtures/environment-fleet/document.json"))?, Err(nev![unhonored(thing(Kind::Environment, "fleet")?, Field::Scheduling, By::Cluster)]), "the fleet golden");
    Ok(())
}

// --- [PLACEMENT]

/// Decision 623 until slice [04] of phase [R] derives the rest (decision 630): over several machines, a thing no place row places is refused by
/// name, and one row of one machine places it.
#[rstest]
#[case::process(&portfolio(r#","processes":{"work":{}}"#), "", || Ok(Subject::Process(process("portfolio", "work")?)))]
#[case::container("", r#","containers":[{"id":"container:search","image":"<image>"}]"#, || thing(Kind::Container, "search"))]
#[case::daemon("", r#","daemons":[{"id":"daemon:sync","command":["sync"]}]"#, || thing(Kind::Daemon, "sync"))]
#[case::instance("", r#","instances":[{"part":"cache","id":"instance:sessions"}]"#, || thing(Kind::Instance, "sessions"))]
fn thing_no_row_places_over_several_machines_is_refused_by_name(#[case] apps: &str, #[case] fields: &str, #[case] subject: fn() -> Result<Subject, Refusal>) -> Outcome {
    assert_planned_refuses(&document("", apps, &format!("{TWO}{fields}")), &[unhonored(subject()?, Field::Place, By::Several)], "decision 623");
    Ok(())
}

/// Decision 623: a place row that makes more than one copy of a container, a daemon, or an instance is refused by name, since this release runs
/// more than one copy of an app process alone.
#[rstest]
#[case::container_on_two_machines(
    r#","containers":[{"id":"container:search","image":"<image>"}],"place":[{"thing":"container:search","on":["machine:web","machine:box"]}]"#,
    || thing(Kind::Container, "search")
)]
#[case::daemon_on_every_machine(r#","daemons":[{"id":"daemon:sync","command":["sync"]}],"place":[{"thing":"daemon:sync"}]"#, || thing(Kind::Daemon, "sync"))]
#[case::instance_of_two_copies(
    r#","instances":[{"part":"cache","id":"instance:sessions"}],"place":[{"thing":"instance:sessions","on":"machine:web","replicas":2}]"#,
    || thing(Kind::Instance, "sessions")
)]
fn place_row_of_copies_of_a_thing_other_than_a_process_is_refused_by_name(#[case] fields: &str, #[case] subject: fn() -> Result<Subject, Refusal>) -> Outcome {
    assert_planned_refuses(&document("", "", &format!("{TWO}{fields}")), &[unhonored(subject()?, Field::Place, By::Copies)], fields);
    Ok(())
}

/// Decision 166, and SHAPE 03.4 for a container and a daemon: an environment of no machine refuses each thing it would place, each by name, and a
/// part at a vendor needs none.
#[rstest]
#[case::process(&portfolio(r#","processes":{"web":{"port":3000}}"#), "", || Ok(vec![Subject::Process(process("portfolio", "web")?)]))]
#[case::implied_web_process(&portfolio(""), "", || Ok(vec![Subject::Process(process("portfolio", "web")?)]))]
#[case::container("", r#","containers":[{"id":"container:search","image":"<image>"}]"#, || Ok(vec![thing(Kind::Container, "search")?]))]
#[case::daemon("", r#","daemons":[{"id":"daemon:sync","command":["sync"]}]"#, || Ok(vec![thing(Kind::Daemon, "sync")?]))]
#[case::instance("", r#","instances":[{"part":"cache","id":"instance:sessions"}]"#, || Ok(vec![thing(Kind::Instance, "sessions")?]))]
fn thing_an_environment_of_no_machine_would_place_is_refused_by_name(#[case] apps: &str, #[case] fields: &str, #[case] subjects: fn() -> Result<Vec<Subject>, Refusal>) -> Outcome {
    let want = subjects()?.into_iter().map(|subject| unhonored(subject, Field::Machines, By::NoMachine)).collect::<Vec<_>>();
    assert_planned_refuses(&document("", apps, fields), &want, "decision 166");
    Ok(())
}

/// Decisions 166 and 620: a database a derived instance holds names its instance by its request, and a bucket at the backend's form needs no machine.
#[test]
fn derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none() -> Outcome {
    let apps = portfolio(r#","needs":{"db":{"postgres":{}},"files":{"bucket":{}}},"processes":{"work":{}}"#);
    let text = document("", &apps, "");
    let db = request("portfolio", "db")?;
    let want = [unhonored(db, Field::Machines, By::NoMachine), unhonored(Subject::Process(process("portfolio", "work")?), Field::Machines, By::NoMachine)];
    assert_planned_refuses(&text, &want, "decision 166");
    Ok(())
}

/// SHAPE 03.5 and DESIGN 08.3 row 03 with open row 121: with one machine, every thing lands on it, a daemon that states no scope runs under the
/// system's supervisor and starts at boot, and one that states user scope starts at its user's login.
#[rstest]
#[case::scope_left_out("", Scope::System, Start::Boot)]
#[case::system_scope_stated(r#","scope":"system""#, Scope::System, Start::Boot)]
#[case::user_scope_stated(r#","scope":"user""#, Scope::User, Start::Login)]
fn daemon_of_an_environment_runs_under_the_systems_supervisor_unless_it_states_its_users(#[case] scope: &str, #[case] want_scope: Scope, #[case] start: Start) -> Outcome {
    let text = document("", "", &format!(r#"{ONE},"daemons":[{{"id":"daemon:sync","command":["sync"]{scope}}}]"#));
    let daemon = Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: CommandLine { program: Program::Bare("sync".to_owned()), arguments: Vec::new() },
        binary: Binary::Present,
        scope: want_scope,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: Limits { memory: None, cpus: None, files: None },
        after: BTreeSet::new(),
        logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }) },
        keep: kept(start, Restart::OnFailure)?,
        on: Id { name: Name::try_new("web")? },
    };
    let want = only("production", Resources { containers: Vec::new(), daemons: vec![daemon], instances: Vec::new() }, Vec::new(), Vec::new())?;
    assert_eq!(planned(&text)?, want, "daemon: {scope}");
    Ok(())
}

/// DESIGN 08.2 and 08.3: a machine is Linux, so systemd refuses what it cannot honor of a daemon there, and Docker what it cannot of a container
/// or an instance, whose row states no port a request goes to (decision 224).
#[rstest]
#[case::user_under_user_scope(r#","daemons":[{"id":"daemon:sync","command":["sync"],"scope":"user","user":"backup"}]"#, Kind::Daemon, "sync", Field::User, Supervisor::Systemd)]
#[case::login_under_system_scope(r#","daemons":[{"id":"daemon:sync","command":["sync"],"keep":{"start":"login"}}]"#, Kind::Daemon, "sync", Field::Start, Supervisor::Systemd)]
#[case::boot_under_user_scope(r#","daemons":[{"id":"daemon:sync","command":["sync"],"scope":"user","keep":{"start":"boot"}}]"#, Kind::Daemon, "sync", Field::Start, Supervisor::Systemd)]
#[case::container_at_login(r#","containers":[{"id":"container:search","image":"<image>","keep":{"start":"login"}}]"#, Kind::Container, "search", Field::Start, Supervisor::Docker)]
fn field_the_supervisor_of_a_machine_cannot_honor_is_refused(#[case] fields: &str, #[case] kind: Kind, #[case] name: &str, #[case] field: Field, #[case] supervisor: Supervisor) -> Outcome {
    assert_planned_refuses(&document("", "", &format!("{ONE}{fields}")), &[unhonored(thing(kind, name)?, field, By::Supervisor(supervisor))], fields);
    Ok(())
}

/// DESIGN 08.2 kept thing 06 and decision 224: Docker keeps an app process, refusing what it cannot honor, and a request that names no port goes
/// to the process's own `port`, where one with none is refused.
#[rstest]
#[case::ready_on_notice(r#"{"port":3000,"keep":{"ready":"notify"}}"#, &[Field::Ready])]
#[case::request_to_its_own_port(r#"{"port":3000,"keep":{"ready":{"http":"/health"}}}"#, &[])]
#[case::request_and_no_port(r#"{"keep":{"ready":{"http":"/health"}}}"#, &[Field::Ready])]
fn process_keep_docker_cannot_honor_is_refused(#[case] web: &str, #[case] fields: &[Field]) -> Outcome {
    let text = document("", &portfolio(&format!(r#","processes":{{"web":{web}}}"#)), ONE);
    let want = fields.iter().map(|field| Ok(unhonored(Subject::Process(process("portfolio", "web")?), field.clone(), By::Supervisor(Supervisor::Docker)))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_planned_refuses(&text, &want, web);
    Ok(())
}

/// Decisions 623 and 635: a routed process runs on each machine its row names, every machine running the reverse proxy over each of its replicas.
#[test]
fn routed_process_on_two_machines_runs_a_replica_on_each() -> Outcome {
    let rows = r#","place":[{"thing":{"app":"app:portfolio","process":"web"},"on":["machine:web","machine:box"],"replicas":2}]"#;
    let text = document(ZONE, &portfolio(r#","processes":{"web":{"port":3000}}"#), &format!("{TWO}{rows}"));
    let runs = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.processes).map(|run| run.on).collect::<Vec<_>>());
    assert_eq!(runs, Ok(vec![spread(&[("box", 1), ("web", 1)])?]), "decision 635: no refusal of a routed process on two machines");
    Ok(())
}

/// SHAPE 03.5 and decisions 176 and 627: one process with a port under its environment's zone derives its route at the zone's apex, beside the
/// routes a writer states, an environment of no zone derives none, and a stated route at the apex replaces it under any path.
#[rstest]
#[case::its_zone(ZONE, WORK, "", &[("web", None, None)])]
#[case::no_zone("", WORK, "", &[])]
#[case::two_ported_processes(ZONE, r#"{"web":{"port":3000},"api":{"port":4000}}"#, "", &[])]
#[case::no_ported_process(ZONE, r#"{"work":{}}"#, "", &[])]
#[case::stated_at_the_apex(ZONE, WORK, r#","routes":[{"target":"container:search"}]"#, &[("search", None, None)])]
#[case::stated_at_the_apex_under_a_path(ZONE, WORK, r#","routes":[{"target":"container:search","path":"/api"}]"#, &[("search", None, Some("/api"))])]
#[case::stated_under_a_subdomain(ZONE, WORK, r#","routes":[{"target":"container:search","subdomain":"search"}]"#, &[("web", None, None), ("search", Some("search"), None)])]
#[case::stated_under_one_subdomain_at_two_paths(
    ZONE,
    WORK,
    r#","routes":[{"target":"container:search","subdomain":"search","path":"/a"},{"target":"container:search","subdomain":"search","path":"/b"}]"#,
    &[("web", None, None), ("search", Some("search"), Some("/a")), ("search", Some("search"), Some("/b"))]
)]
fn route_derives_from_one_ported_process_under_its_environments_zone(
    #[case] zone: &str,
    #[case] processes: &str,
    #[case] stated: &str,
    #[case] want: &[(&str, Option<&str>, Option<&str>)],
) -> Outcome {
    let fields = format!(r#"{ONE},"containers":[{{"id":"container:search","image":"<image>","port":8080}}]{stated}"#);
    let text = document(zone, &portfolio(&format!(r#","processes":{processes}"#)), &fields);
    // Each route wanted under the zone, by its target, `web` of `portfolio` or the container `search`, its subdomain, and its path.
    let wanted = |(target, subdomain, path): &(&str, Option<&str>, Option<&str>)| -> Result<Route, Failure> {
        let target = if *target == "web" { Target::Process(process("portfolio", "web")?) } else { Target::Container(Id { name: Name::try_new(*target)? }) };
        Ok(Route { target, subdomain: subdomain.map(Domain::try_new).transpose()?, path: path.map(str::parse).transpose()?, timeout: None, zone: None })
    };
    let mut want = want.iter().map(wanted).collect::<Result<Vec<_>, _>>()?;
    want.sort_by_cached_key(|route| (route.subdomain.clone(), route.path.clone()));
    let routes = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.routes).collect::<Vec<_>>());
    assert_eq!(routes, Ok(want), "zone: {zone}, routes: {stated}");
    Ok(())
}

/// The process `work` of `portfolio`, of no port, its place row of these fields over these machines, of `box`, `edge`, and `web`.
fn worked(fields: &str, machines: &[&str]) -> String {
    /// Machines `box`, `edge`, and `web`, owned, of an environment.
    const THREE: &str = concat!(
        r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:edge","capacity":{"ssh":{"host":"203.0.113.9"}}},"#,
        r#"{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#
    );
    let on = machines.iter().map(|machine| format!(r#""machine:{machine}""#)).collect::<Vec<_>>().join(",");
    let on = if machines.is_empty() { String::new() } else { format!(r#","on":[{on}]"#) };
    let row = format!(r#","place":[{{"thing":{{"app":"app:portfolio","process":"work"}}{on}{fields}}}]"#);
    document("", &portfolio(r#","processes":{"work":{}}"#), &format!("{THREE}{row}"))
}

/// Decisions 623 and 630: `replicas` of a place row is a process's total, each machine its `on` names taking that total divided by their count and
/// the first machines by name one more for the remainder, in whichever order `on` lists them, so a total below the machines runs one on each of
/// the first, and a row of no `on` counts every machine, one on each where it states no `replicas`, so a machine row added needs no edit.
#[rstest]
#[case::left_out_on_every_machine("", &[], &[("box", 1), ("edge", 1), ("web", 1)])]
#[case::left_out_over_two_machines("", &["web", "box"], &[("box", 1), ("web", 1)])]
#[case::four_over_every_machine(r#","replicas":4"#, &[], &[("box", 2), ("edge", 1), ("web", 1)])]
#[case::one_on_one_machine(r#","replicas":1"#, &["box"], &[("box", 1)])]
#[case::as_many_as_its_machines(r#","replicas":2"#, &["web", "box"], &[("box", 1), ("web", 1)])]
#[case::one_left_over_two_machines(r#","replicas":3"#, &["web", "box"], &[("box", 2), ("web", 1)])]
#[case::two_left_over_three_machines(r#","replicas":5"#, &["web", "edge", "box"], &[("box", 2), ("edge", 2), ("web", 1)])]
#[case::one_left_over_three_machines(r#","replicas":7"#, &["edge", "web", "box"], &[("box", 3), ("edge", 2), ("web", 2)])]
#[case::one_over_two_machines(r#","replicas":1"#, &["web", "box"], &[("box", 1)])]
#[case::two_over_three_machines(r#","replicas":2"#, &["web", "edge", "box"], &[("box", 1), ("edge", 1)])]
fn replicas_spread_as_a_total_over_the_machines_a_place_row_names(#[case] fields: &str, #[case] machines: &[&str], #[case] want: &[(&str, usize)]) -> Outcome {
    let runs = planned(&worked(fields, machines))?.map(|placed| placed.into_values().flat_map(|placement| placement.processes).map(|run| run.on).collect::<Vec<_>>());
    assert_eq!(runs, Ok(vec![spread(want)?]), "replicas {fields} over {machines:?}");
    Ok(())
}

/// Decision 529: a reverse proxy instance runs on each machine a route lands on, its target's, and on no other.
#[rstest]
#[case::no_route("", "", &[])]
#[case::derived_route_to_a_process_on_web(ZONE, "", &["web"])]
#[case::route_to_a_process_its_place_row_moves(ZONE, "box", &["box"])]
#[case::routes_to_a_process_and_a_container_on_two_machines(ZONE, r#"web","routes":[{"target":"container:search","subdomain":"search"}],"x":"#, &["box", "web"])]
fn reverse_proxy_runs_on_each_machine_a_route_lands_on(#[case] zone: &str, #[case] web: &str, #[case] machines: &[&str]) -> Outcome {
    let search = r#","containers":[{"id":"container:search","image":"<image>","port":8080}]"#;
    let (web, routes) = match web.split_once(r#"","routes":"#) {
        Some((on, rest)) => (on.to_owned(), format!(r#","routes":{}"#, rest.trim_end_matches(r#","x":"#))),
        None => (if web.is_empty() { "web".to_owned() } else { web.to_owned() }, String::new()),
    };
    let rows = placing(&[(&row_of("portfolio", "web"), &web), (r#""container:search""#, "box")]);
    let text = document(zone, &portfolio(r#","processes":{"web":{"port":3000}}"#), &format!("{TWO}{search}{rows}{routes}"));
    let proxies = planned(&text)?.map(|placed| {
        let instances = placed.into_values().flat_map(|placement| placement.resources.instances);
        instances.filter(|instance| instance.category == Category::ReverseProxy).collect::<Vec<_>>()
    });
    assert_eq!(proxies, Ok(machines.iter().map(|machine| proxy(machine)).collect::<Result<Vec<_>, _>>()?), "zone: {zone}, web: {web}");
    Ok(())
}

/// Decision 528: an app process publishes no host port, so two processes of one port share a machine, and a part a process on another machine
/// reads, through its app's share, a database of its queue's own among them, or as a sender its database admits, publishes each port of its member
/// on its own machine's private address (decision 258), so two holders of one port there are refused as that port by both, PostgreSQL's 5432 and `PgBouncer`'s 6432 (decision 269), Valkey's
/// 6379 for a cache and kept key-value data alike (decision 484), and `RustFS`'s S3 port 9000, a derived one named by each share it holds. The
/// app `docs`, of no request, reads no part where it runs.
#[rstest]
#[case::two_processes_of_one_port_on_one_machine(r#","processes":{"web":{"port":3000}}"#, r#","processes":{"web":{"port":3000}}"#, "", &[], &[], || Ok(vec![]))]
#[case::two_databases_on_one_machine_read_from_another(
    r#","needs":{"db":{"postgres":{}}}"#,
    r#","needs":{"db":{"postgres":{}}}"#,
    r#","instances":[{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:main""#, r#""instance:own""#],
    &[5432, 6432],
    || Ok(vec![thing(Kind::Instance, "main")?, thing(Kind::Instance, "own")?])
)]
#[case::a_queues_database_and_a_database_on_one_machine_read_from_another(
    r#","needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#,
    r#","needs":{"db":{"postgres":{}}}"#,
    r#","instances":[{"part":"postgres","id":"instance:main","serves":["app:portfolio"]},{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:main""#, r#""instance:own""#],
    &[5432, 6432],
    || Ok(vec![thing(Kind::Instance, "main")?, thing(Kind::Instance, "own")?])
)]
#[case::a_queues_database_its_one_app_reads_on_its_own_machine(
    r#","needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}},"processes":{"web":{}}"#,
    r#","needs":{"db":{"postgres":{}}},"processes":{"web":{}}"#,
    r#","instances":[{"part":"postgres","id":"instance:main","serves":["app:portfolio"]},{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:main""#, r#""instance:own""#, r#"{"app":"app:portfolio","process":"web"}"#],
    &[],
    || Ok(vec![])
)]
#[case::a_derived_database_beside_a_writers_read_from_another(
    r#","needs":{"db":{"postgres":{}}},"processes":{"web":{}}"#,
    r#","needs":{"db":{"postgres":{}}},"processes":{"web":{}}"#,
    r#","instances":[{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:own""#, r#""postgres""#, r#"{"app":"app:docs","process":"web"}"#],
    &[5432, 6432],
    || Ok(vec![request("portfolio", "db")?, thing(Kind::Instance, "own")?])
)]
#[case::two_databases_each_read_on_its_own_machine_alone(
    r#","needs":{"db":{"postgres":{}}},"processes":{"web":{}}"#,
    r#","needs":{"db":{"postgres":{}}},"processes":{"web":{}}"#,
    r#","instances":[{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:main""#, r#""instance:own""#, r#"{"app":"app:portfolio","process":"web"}"#, r#"{"app":"app:resize","process":"web"}"#],
    &[],
    || Ok(vec![])
)]
#[case::one_derived_database_of_two_shares_read_from_another(
    r#","needs":{"db":{"postgres":{}},"logs":{"postgres":{}}},"processes":{"web":{}}"#,
    "",
    "",
    &[r#""postgres""#, r#"{"app":"app:resize","process":"web"}"#, r#"{"app":"app:docs","process":"web"}"#],
    &[],
    || Ok(vec![])
)]
#[case::a_cache_and_kept_data_on_one_machine_read_from_another(
    r#","needs":{"cache":"cache","sessions":"kv"},"processes":{"web":{}}"#,
    "",
    "",
    &[r#""cache""#, r#""kv""#, r#"{"app":"app:resize","process":"web"}"#, r#"{"app":"app:docs","process":"web"}"#],
    &[6379],
    || Ok(vec![request("portfolio", "cache")?, request("portfolio", "sessions")?])
)]
#[case::two_rustfs_buckets_on_one_machine_read_from_another(
    r#","needs":{"files":{"bucket":{}}},"processes":{"web":{}}"#,
    r#","needs":{"files":{"bucket":{}}},"processes":{"web":{}}"#,
    r#","members":["rustfs"],"instances":[{"part":"bucket","id":"instance:own","serves":["app:resize"]}]"#,
    &[r#""instance:own""#, r#""bucket""#, r#"{"app":"app:docs","process":"web"}"#],
    &[9000],
    || Ok(vec![request("portfolio", "files")?, thing(Kind::Instance, "own")?])
)]
fn two_holders_of_one_host_port_on_one_machine_are_refused_by_both(
    #[case] portfolio_fields: &str,
    #[case] resize: &str,
    #[case] fields: &str,
    #[case] on_box: &[&str],
    #[case] ports: &[u16],
    #[case] by: fn() -> Result<Vec<Subject>, Failure>,
) -> Outcome {
    // Each app states its `web`, since a place row names no implied one (decision 372).
    let web = |stated: &str| if stated.contains("processes") { stated.to_owned() } else { format!(r#"{stated},"processes":{{"web":{{}}}}"#) };
    let docs = r#"{"id":"app:docs","source":{"node":{"folder":"./apps/docs"}},"processes":{"web":{}}}"#;
    let apps = [portfolio(&web(portfolio_fields)), format!(r#"{{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}}{}}}"#, web(resize)), docs.to_owned()].join(",");
    // Each process no case moves to `box` runs on `web`.
    let on_web = [row_of("portfolio", "web"), row_of("resize", "web"), row_of("docs", "web")].into_iter().filter(|thing| !on_box.contains(&thing.as_str()));
    let rows = on_web.map(|thing| (thing, "web")).chain(on_box.iter().map(|thing| ((*thing).to_owned(), "box"))).collect::<Vec<_>>();
    let rows = placing(&rows.iter().map(|(thing, machine)| (thing.as_str(), *machine)).collect::<Vec<_>>());
    let text = document("", &apps, &format!("{TWO}{fields}{rows}"));
    let (ports, by) = (ports.iter().map(|port| NonZero::try_from(*port)).collect::<Result<Vec<_>, _>>()?, by()?.into_iter().collect());
    let want = NEBTreeSet::try_from_set(by).into_iter().flat_map(|by| ports.iter().map(move |port| Refusal::Duplicate { subject: Subject::Port(*port), by: by.clone() })).collect::<Vec<_>>();
    assert_planned_refuses(&text, &want, fields);
    Ok(())
}

/// SHAPE 03.2 row 10: an app an environment's `apps` leaves out requests nothing and derives no route there, so its extension no image holds and
/// its ported process leave that environment placing the one app it runs.
#[test]
fn app_its_environment_leaves_out_derives_no_share_and_no_route() -> Outcome {
    let resize = r#"{"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},"needs":{"db":{"postgres":{"extensions":["timescaledb"]}}},"processes":{"web":{"port":4000}}}"#;
    let apps = [portfolio(r#","processes":{"web":{"port":3000}}"#), resize.to_owned()].join(",");
    let text = document(ZONE, &apps, &format!(r#"{ONE},"apps":["app:portfolio"]"#));
    let web = process("portfolio", "web")?;
    let route = Route { target: Target::Process(web.clone()), subdomain: None, path: None, timeout: None, zone: None };
    let resources = Resources { containers: Vec::new(), daemons: Vec::new(), instances: vec![proxy("web")?] };
    assert_eq!(planned(&text)?, only("production", resources, vec![Run { process: web, on: spread(&[("web", 1)])?, keep: always()? }], vec![route])?, "the app `resize` left out");
    Ok(())
}

// --- [FORMS]

/// DESIGN 05 and decisions 620 and 623: a bucket takes its place row's form, else its environment's `forms`, else the backend's, and a row on a
/// machine holds it self-hosted there, where `members` serves its category by another member.
#[rstest]
#[case::backblaze_of_the_backend("", || Ok(Form::Vendor(Vendor::Backblaze)))]
#[case::backblaze_beside_a_member(r#","members":["rustfs"]"#, || Ok(Form::Vendor(Vendor::Backblaze)))]
#[case::cloudflare_of_the_environment(r#","forms":["cloudflare.r2"]"#, || Ok(Form::Vendor(Vendor::Cloudflare)))]
#[case::cloudflare_of_its_row(r#","place":[{"thing":"bucket","on":"cloudflare.r2"}]"#, || Ok(Form::Vendor(Vendor::Cloudflare)))]
#[case::seaweedfs_by_its_row(r#","place":[{"thing":"bucket","on":"machine:web"}]"#, || Ok(Form::Machine { member: Member::Seaweedfs, on: Id { name: Name::try_new("web")? }, keep: always()? }))]
#[case::rustfs_by_members(
    r#","members":["rustfs"],"place":[{"thing":"bucket","on":"machine:web"}]"#,
    || Ok(Form::Machine { member: Member::Rustfs, on: Id { name: Name::try_new("web")? }, keep: always()? })
)]
fn bucket_takes_the_form_and_member_its_environment_gives(#[case] fields: &str, #[case] form: fn() -> Result<Form, Refusal>) -> Outcome {
    let text = document("", &portfolio(r#","needs":{"files":{"bucket":{}}}"#), &format!("{ONE}{fields}"));
    let form = form()?;
    let files = Share { owner: Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: "files".parse()? }, kind: ShareKind::Bucket };
    let instances = planned(&text)?
        .map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.category, instance.shares, instance.placed.form)).collect::<Vec<_>>());
    assert_eq!(instances, Ok(vec![(Category::ObjectStorage, vec![files], form)]), "fields: {fields}");
    Ok(())
}

/// Decision 164: two forms or two members of one category are refused by their environment, once however many repeat.
#[rstest]
#[case::two_forms_of_object_storage(r#","forms":["backblaze.b2","cloudflare.r2"]"#, Field::Forms)]
#[case::one_form_twice(r#","forms":["cloudflare.r2","cloudflare.r2","cloudflare.r2"]"#, Field::Forms)]
#[case::one_member_twice(r#","members":["rustfs","rustfs"]"#, Field::Members)]
fn two_forms_or_members_of_one_category_are_refused(#[case] fields: &str, #[case] field: Field) -> Outcome {
    assert_planned_refuses(&document("", "", &format!("{ONE}{fields}")), &[unhonored(thing(Kind::Environment, "production")?, field, By::Twice)], fields);
    Ok(())
}

/// Decisions 169, 174, and 638 and DESIGN 05: an instance at a vendor's form refuses a `major` its vendor does not serve, which no object storage
/// vendor serves, and one that leaves it out is kept.
#[rstest]
#[case::major_stated(r#","major":4"#, &[Field::Major])]
#[case::left_out("", &[])]
fn instance_at_a_vendor_refuses_a_major_it_does_not_serve(#[case] stated: &str, #[case] fields: &[Field]) -> Outcome {
    let text = document("", "", &format!(r#"{ONE},"forms":["cloudflare.r2"],"instances":[{{"part":"bucket","id":"instance:files"{stated}}}]"#));
    let want = fields.iter().map(|field| Ok(unhonored(thing(Kind::Instance, "files")?, field.clone(), By::Form(Vendor::Cloudflare)))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_planned_refuses(&text, &want, stated);
    Ok(())
}

/// An environment of one instance `main` of a part, at a stated `major`, beside these fields, a bucket placed on `web` (decision 623).
fn raised(part: &str, members: &str, stated: u16) -> String {
    document("", "", &format!(r#"{ONE}{members},"instances":[{{"part":"{part}","id":"instance:main","major":{stated}}}],"place":[{{"thing":"instance:main","on":"machine:web"}}]"#))
}

/// Decision 174 and DESIGN 06.7: an instance's `major` is the one its member's pin names, 19 for PostgreSQL, 9 for Valkey, and 1 for `RustFS`
/// where `members` names it.
#[rstest]
#[case::the_catalogs("postgres", "", 19)]
#[case::valkeys("cache", "", 9)]
#[case::rustfs_where_members_names_it("bucket", r#","members":["rustfs"]"#, 1)]
fn instance_major_the_catalog_names_is_kept(#[case] part: &str, #[case] members: &str, #[case] stated: u16) -> Outcome {
    let majors = planned(&raised(part, members, stated))?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| instance.placed.id).collect::<Vec<_>>());
    assert_eq!(majors, Ok(vec![Some(Id { name: Name::try_new("main")? })]), "major {stated} of {part}");
    Ok(())
}

/// Decision 174 and DESIGN 06.7: a `major` other than the one its member's pin names is refused by name, 4 for SeaweedFS among them where
/// `members` names `RustFS`.
#[rstest]
#[case::one_below("postgres", "", 18)]
#[case::one_above("postgres", "", 20)]
#[case::one_below_valkeys("cache", "", 8)]
#[case::seaweedfs_above("bucket", "", 5)]
#[case::seaweedfs_where_members_names_rustfs("bucket", r#","members":["rustfs"]"#, 4)]
fn instance_major_the_catalog_does_not_name_is_refused(#[case] part: &str, #[case] members: &str, #[case] stated: u16) -> Outcome {
    assert_planned_refuses(&raised(part, members, stated), &[unhonored(thing(Kind::Instance, "main")?, Field::Major, By::Catalog)], &format!("major {stated} of {part}"));
    Ok(())
}

// --- [INSTANCES]

/// Decisions 484, 568, and 572: a `kv()` derives a Valkey instance of its own, and a `stream()` sits on the PostgreSQL instance, so no stream's
/// entries share its memory.
#[test]
fn kv_derives_a_valkey_instance_and_a_stream_sits_on_postgres() -> Outcome {
    let text = document("", &portfolio(r#","needs":{"sessions":"kv","events":{"stream":{}}}"#), ONE);
    let owner = |key: &str| -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: key.parse()? }) };
    let on_web = |member| -> Result<Form, Refusal> { Ok(Form::Machine { member, on: Id { name: Name::try_new("web")? }, keep: always()? }) };
    let held = planned(&text)?
        .map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.category, instance.shares, instance.placed.form)).collect::<Vec<_>>());
    let want = vec![
        (Category::RelationalDatabase, vec![Share { owner: owner("events")?, kind: ShareKind::Stream }], on_web(Member::Postgres)?),
        (Category::KeyValue, vec![Share { owner: owner("sessions")?, kind: ShareKind::Prefix }], on_web(Member::Valkey)?),
    ];
    assert_eq!(held, Ok(want), "decisions 568 and 572: Valkey for the `kv()`, PostgreSQL for the `stream()`");
    Ok(())
}

/// SHAPE 03.2 and decisions 153 and 154: a second instance whose `serves` names an app holds that app's share, and the derived instance holds the
/// rest, both on the environment's one machine.
#[test]
fn second_instance_holds_the_share_of_the_app_it_serves() -> Outcome {
    let apps = [portfolio(r#","needs":{"db":{"postgres":{}}}"#), r#"{"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},"needs":{"db":{"postgres":{}}}}"#.to_owned()].join(",");
    let text = document("", &apps, &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:own","serves":["app:resize"]}}]"#));
    let database = |app: &str| -> Result<Share, Refusal> {
        Ok(Share { owner: Owner::App { app: Id { name: Name::try_new(app)? }, key: "db".parse()? }, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None } })
    };
    let on_web = || -> Result<Form, Refusal> { Ok(Form::Machine { member: Member::Postgres, on: Id { name: Name::try_new("web")? }, keep: always()? }) };
    let placed = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).collect::<Vec<_>>());
    let want = vec![
        Instance { category: Category::RelationalDatabase, shares: vec![database("portfolio")?], placed: Placed { id: None, form: on_web()? } },
        Instance { category: Category::RelationalDatabase, shares: vec![database("resize")?], placed: Placed { id: Some(Id { name: Name::try_new("own")? }), form: on_web()? } },
    ];
    assert_eq!(placed, Ok(want), "decisions 153 and 154");
    Ok(())
}

/// Decisions 153 and 371: an instance whose `serves` names a queue the backend owns holds that queue, and no instance is derived for it.
#[test]
fn instance_serving_a_named_queue_holds_it() -> Outcome {
    let text = document(
        "",
        &portfolio(r#","needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#),
        &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:main"}},{{"part":"postgres","id":"instance:jobs","serves":[{{"queue":{{"name":"uploads"}}}}]}}]"#),
    );
    let held = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.placed.id, instance.shares)).collect::<Vec<_>>());
    let uploads = Share { owner: Owner::Backend { name: Name::try_new("uploads")? }, kind: ShareKind::Queue };
    assert_eq!(held, Ok(vec![(Some(Id { name: Name::try_new("jobs")? }), vec![uploads]), (Some(Id { name: Name::try_new("main")? }), Vec::new())]), "decisions 153 and 371");
    Ok(())
}

/// SHAPE 03.2 and DESIGN 04: only a second instance of one member states `serves`, so a second that states none is refused by name, in whichever
/// order a writer lists the two, and one instance each of two members, or of two categories one member serves, needs none.
#[rstest]
#[case::neither_serves(r#"{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:spare"}"#, &["spare"])]
#[case::three_of_which_none_serves(
    r#"{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:spare"},{"part":"postgres","id":"instance:third"}"#,
    &["spare", "third"]
)]
#[case::the_first_serves(r#"{"part":"postgres","id":"instance:own","serves":["app:portfolio"]},{"part":"postgres","id":"instance:main"}"#, &[])]
#[case::one_each_of_two_members(r#"{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:sessions"}"#, &[])]
#[case::one_each_of_two_categories_of_one_member(r#"{"part":"cache","id":"instance:sessions"},{"part":"stream","id":"instance:events"}"#, &[])]
fn second_instance_of_one_member_stating_no_serves_is_refused(#[case] instances: &str, #[case] refused: &[&str]) -> Outcome {
    let text = document("", &portfolio(r#","needs":{"db":{"postgres":{}}}"#), &format!(r#"{ONE},"instances":[{instances}]"#));
    let want = refused.iter().map(|name| Ok(unhonored(thing(Kind::Instance, name)?, Field::Serves, By::Second))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_planned_refuses(&text, &want, instances);
    Ok(())
}

/// The app `portfolio` holding the database `db` and passing the queue `uploads`, beside the app `resize` of no request, in an environment of
/// these instances.
fn passing(instances: &str) -> String {
    let apps =
        [portfolio(r#","needs":{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#), r#"{"id":"app:resize","source":{"node":{"folder":"./apps/resize"}}}"#.to_owned()];
    document("", &apps.join(","), &format!(r#"{ONE},"instances":[{instances}]"#))
}

/// Decision 153: a share two of a writer's instances take alike is refused by them, a shared queue its app passes among them.
#[test]
fn share_two_instances_take_alike_is_refused_by_both() -> Outcome {
    let text = passing(r#"{"part":"postgres","id":"instance:one","serves":["app:portfolio"]},{"part":"postgres","id":"instance:two","serves":["app:portfolio"]}"#);
    let (db, uploads) = (Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: "db".parse()? }, Owner::Backend { name: Name::try_new("uploads")? });
    let both = nebts![thing(Kind::Instance, "one")?, thing(Kind::Instance, "two")?];
    assert_planned_refuses(&text, &[Refusal::Duplicate { subject: Subject::Owner(db), by: both.clone() }, Refusal::Duplicate { subject: Subject::Owner(uploads), by: both }], "decision 153");
    Ok(())
}

/// Decision 153: an instance that names a shared queue takes it before one that names an app passing it, which holds that app's own share, and
/// one that names an app passing no queue takes neither, which stay on the instance that states no `serves` or on the derived one.
#[rstest]
#[case::one_stating_no_serves_replaces_the_derived(r#"{"part":"postgres","id":"instance:main"}"#, &[(Some("main"), &["db", "uploads"][..])])]
#[case::one_names_the_queue_and_one_its_app(
    r#"{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"uploads"}}]},{"part":"postgres","id":"instance:own","serves":["app:portfolio"]}"#,
    &[(Some("jobs"), &["uploads"][..]), (Some("own"), &["db"][..])]
)]
#[case::one_names_an_app_passing_no_queue(r#"{"part":"postgres","id":"instance:own","serves":["app:resize"]}"#, &[(None, &["db", "uploads"][..]), (Some("own"), &[][..])])]
fn named_queue_goes_where_it_is_named(#[case] instances: &str, #[case] held: &[(Option<&str>, &[&str])]) -> Outcome {
    let (db, uploads) = (Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: "db".parse()? }, Owner::Backend { name: Name::try_new("uploads")? });
    // A share by the word a case names it: the database `db` of `portfolio`, or the queue `uploads` it passes.
    let share = |word: &&str| {
        if *word == "db" { Share { owner: db.clone(), kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None } } } else { Share { owner: uploads.clone(), kind: ShareKind::Queue } }
    };
    let held =
        held.iter().map(|(name, shares)| Ok((name.map(Name::try_new).transpose()?.map(|name| Id { name }), shares.iter().map(share).collect::<Vec<_>>()))).collect::<Result<Vec<_>, Refusal>>()?;
    let got =
        planned(&passing(instances))?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.placed.id, instance.shares)).collect::<Vec<_>>());
    assert_eq!(got, Ok(held), "instances: {instances}");
    Ok(())
}

/// Decisions 161 and 176 hold a derived route to its address as check holds a stated one: two apps that each derive the apex of the one zone, and
/// an apex another environment states under any path or derives, are refused as that address, naming each environment that routes it, by the
/// plan of each.
#[rstest]
#[case::two_apps_of_one_environment(r#","processes":{"web":{"port":4000}}"#, None, &["production"])]
#[case::another_environment_states_it(
    "",
    Some(r#","containers":[{"id":"container:search","image":"<image>","port":8080}],"routes":[{"target":"container:search"}]"#),
    &["production", "staging"]
)]
#[case::another_environment_states_it_under_a_path(
    "",
    Some(r#","containers":[{"id":"container:search","image":"<image>","port":8080}],"routes":[{"target":"container:search","path":"/api"}]"#),
    &["production", "staging"]
)]
#[case::another_environment_derives_it("", Some(""), &["production", "staging"])]
#[case::one_environment_one_app("", None, &[])]
fn derived_route_at_an_address_routed_twice_is_refused_by_its_environments(#[case] resize: &str, #[case] staging: Option<&str>, #[case] by: &[&str]) -> Outcome {
    let apps = [portfolio(r#","processes":{"web":{"port":3000}}"#), format!(r#"{{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}}{resize}}}"#)].join(",");
    // `staging`, where stated, closes the fields of `production`, on a machine of its own.
    let stage = r#","machines":[{"id":"machine:stage","capacity":{"ssh":{"host":"203.0.113.9"}}}]"#;
    let fields = staging.map_or_else(|| ONE.to_owned(), |staging| format!(r#"{ONE}}},{{"id":"environment:staging"{ZONE}{stage}{staging}"#));
    let text = document(ZONE, &apps, &fields);
    let apex = Subject::from(Row::Route { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: None, path: None });
    let routing = by.iter().map(|name| thing(Kind::Environment, name)).collect::<Result<BTreeSet<_>, _>>()?;
    let want = NEBTreeSet::try_from_set(routing).map_or_default(|routing| by.iter().map(|_| Refusal::Duplicate { subject: apex.clone(), by: routing.clone() }).collect::<Vec<_>>());
    assert_planned_refuses(&text, &want, &fields);
    Ok(())
}

/// Decision 156: a stated `'cluster'` is refused beside each refusal of its environment that reads no cluster: an extension its requests name, and
/// a field systemd refuses of a daemon, which stays a unit under a cluster (decision 37), under system scope where it states none (DESIGN 08.3).
#[test]
fn cluster_is_refused_beside_its_requests_and_its_daemons() -> Outcome {
    let fields = format!(r#"{ONE},"scheduling":"cluster","daemons":[{{"id":"daemon:sync","command":["sync"],"keep":{{"start":"login"}}}}]"#);
    let text = document("", &portfolio(r#","needs":{"db":{"postgres":{"extensions":["timescaledb"]}}}"#), &fields);
    let db = request("portfolio", "db")?;
    let want = [
        unhonored(thing(Kind::Environment, "production")?, Field::Scheduling, By::Cluster),
        unhonored(db, Field::Extension("timescaledb".to_owned()), By::Postgres),
        unhonored(thing(Kind::Daemon, "sync")?, Field::Start, By::Supervisor(Supervisor::Systemd)),
    ];
    assert_planned_refuses(&text, &want, "decisions 37 and 156");
    Ok(())
}
