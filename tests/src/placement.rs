//! The resolver over each named environment: the form each category takes, the machine each thing lands on, each default a writer leaves to
//! what a thing is and where it runs, each route derived, and every refusal planning makes of them.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_catalog::{Category, Member, major};
use zirbana_document::{Binary, CommandLine, Container, Daemon, Limits, Logs, Program, Route, Scope, Target};
use zirbana_resolver::{Form, Instance, Keep, Placed, Placement, Resources, Run, Share, placed};
use zirbana_types::{Attempts, By, Domain, Duration, Field, HttpProbe, Id, Kind, Lifetime, Name, Owner, ProcessReference, Ready, Refusal, Restart, Size, Start, Stop, Subject, Supervisor, ZoneId};

use crate::document::{assert_refusals, checked};

/// The golden documents of the environment slice that more than one case reads.
const PRODUCTION: &str = include_str!("../fixtures/environment-production/document.json");
const FLEET: &str = include_str!("../fixtures/environment-fleet/document.json");

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
}

/// What a test returns: nothing, or the first fault of its own arrangement.
type Outcome = Result<(), Failure>;

/// What planning a document's text places in each environment, or every refusal of its check or of its placing.
type Planned = Result<BTreeMap<Id<{ Kind::Environment }>, Placement>, NEVec<Refusal>>;

/// What planning a document's text gives, each list in one order, since no line orders resources, processes, shares, or routes.
fn planned(text: &str) -> Result<Planned, serde_path_to_error::Error<serde_json::Error>> {
    let settled = |Placement { resources: Resources { mut containers, mut daemons, instances }, mut processes, mut routes }: Placement| {
        containers.sort_by(|one, other| one.id.cmp(&other.id));
        daemons.sort_by(|one, other| one.id.cmp(&other.id));
        let mut instances = instances
            .into_iter()
            .map(|Instance { category, member, mut shares, placed }| {
                shares.sort();
                Instance { category, member, shares, placed }
            })
            .collect::<Vec<_>>();
        instances.sort_by(|one, other| (one.category, one.member, &one.placed.id).cmp(&(other.category, other.member, &other.placed.id)));
        processes.sort_by(|one, other| one.process.cmp(&other.process));
        routes.sort_by_cached_key(|route| Subject::from(route));
        Placement { resources: Resources { containers, daemons, instances }, processes, routes }
    };
    checked(text).map(|checked| checked.and_then(|document| placed(&document)).map(|placed| placed.into_iter().map(|(id, placement)| (id, settled(placement))).collect()))
}

/// A thing of this kind and name, as a refusal names it.
fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Ok(Subject::Thing { kind, name: Name::try_new(name)? }) }

/// A process of an app.
fn process(app: &str, name: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: Id { name: Name::try_new(app)? }, process: Name::try_new(name)? }) }

/// A field its subject holds that planning refuses.
const fn unhonored(subject: Subject, field: Field, by: By) -> Refusal { Refusal::Unhonored { subject, field, by } }

/// How a thing is kept that states no `keep`, by its start and restart: ready once started, stopped within 10 seconds (DESIGN 08.2[03]-[05]).
fn kept(start: Start, restart: Restart) -> Result<Keep, Refusal> {
    Ok(Keep { start, restart, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: Duration::try_from(10.seconds())? } })
}

/// A part self-hosted in a container, and an app process, are kept at boot, always (DESIGN 08.2 kept things 05 and 06).
fn always() -> Result<Keep, Refusal> { kept(Start::Boot, Restart::Always) }

/// One environment placing these resources, processes, and routes.
fn only(name: &str, resources: Resources<Id<{ Kind::Machine }>, Placed>, processes: Vec<Run>, routes: Vec<Route>) -> Result<Planned, Refusal> {
    Ok(Ok(BTreeMap::from([(Id { name: Name::try_new(name)? }, Placement { resources, processes, routes })])))
}

/// One environment placing nothing.
fn empty(name: &str) -> Result<Planned, Refusal> { only(name, Resources { containers: Vec::new(), daemons: Vec::new(), instances: Vec::new() }, Vec::new(), Vec::new()) }

/// Asserts that planning a document's text refuses each of `want` and nothing else, in any order.
fn assert_planned_refuses(text: &str, want: &[Refusal], context: &str) { assert_refusals(text, |text| checked(text).map(|checked| checked.and_then(|document| placed(&document))), want, context); }

/// A backend `studio` with an account of a store and a secret store, these apps, and one environment `production` of these fields.
fn document(account: &str, apps: &str, fields: &str) -> String {
    format!(
        r#"{{"schema":"<version>","backend":"studio","account":{{"secrets":{{"doppler.project":{{"name":"studio"}}}},"store":{{"backblaze.b2":{{"bucket":"studio-state"}}}}{account}}},
        "apps":[{apps}],"environments":[{{"id":"environment:production"{fields}}}]}}"#
    )
}

/// The app `portfolio` on a bare node source, stating these fields after its source.
fn portfolio(fields: &str) -> String { format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}{fields}}}"#) }

/// Machines `web` and `box`, owned, of an environment.
const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;

/// The machine `web`, owned, alone in an environment.
const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

/// The account's private network.
const NETWORK: &str = r#","network":"tailscale.tailnet""#;

/// The production golden, self-hosted and on the account's private network, which places every part and process it states.
fn production_placed() -> String {
    PRODUCTION
        .replace(r#""hosting": "vendor""#, r#""hosting": "self""#)
        .replace(r#""store": { "backblaze.b2": { "bucket": "studio-state" } }"#, r#""store": { "backblaze.b2": { "bucket": "studio-state" } }, "network": "tailscale.tailnet""#)
}

// --- [GOLDEN]

/// Decision 166: an environment of no machine places nothing where nothing needs a machine, and decision 109 derives no instance where no app
/// requests a share.
#[test]
fn bare_golden_places_nothing() -> Outcome {
    assert_eq!(planned(include_str!("../fixtures/environment-bare/document.json"))?, empty("production")?, "the bare golden");
    Ok(())
}

/// SHAPE 03.5: one owned machine is its environment's `on`, and an environment of no app, container, or daemon places nothing on it.
#[test]
fn owned_golden_places_nothing_on_its_one_machine() -> Outcome {
    assert_eq!(planned(include_str!("../fixtures/environment-owned/document.json"))?, empty("home")?, "the owned golden");
    Ok(())
}

/// The production golden under `hosting: 'vendor'`: no vendor of the backend (Cloudflare, Doppler, Backblaze) offers a relational database,
/// so each PostgreSQL instance is refused by name (decision 110), and its processes on `web` and `box` with no private network are refused by
/// their environment (decision 44).
#[test]
fn production_golden_is_refused_for_its_hosted_parts_and_its_unjoined_machines() -> Outcome {
    let want = [
        unhonored(thing(Kind::Instance, "main")?, Field::Hosting, By::NoVendor),
        unhonored(thing(Kind::Instance, "jobs")?, Field::Hosting, By::NoVendor),
        unhonored(thing(Kind::Environment, "production")?, Field::Machines, By::NoNetwork),
    ];
    assert_planned_refuses(PRODUCTION, &want, "the production golden");
    Ok(())
}

/// The production golden self-hosted on the account's private network: each thing on its own `on` or on `web`, a daemon under system scope
/// starting at boot (DESIGN 08.3[03], open row 121), the queue `uploads` on `jobs`, whose `serves` names it, and `main` holding no share, `work` of
/// `portfolio` on `box` by its place row, and the three routes as stated, since two zones derive none (SHAPE 03.5).
#[test]
fn production_golden_self_hosted_places_every_part_and_process() -> Outcome {
    let (web, on_box) = (Id { name: Name::try_new("web")? }, Id { name: Name::try_new("box")? });
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: None,
        env: BTreeMap::new(),
        lifetime: Lifetime::Stable,
        keep: Keep { ready: Some(Ready::Http(HttpProbe { http: "/health".parse()?, .. })), ..always()? },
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
        logs: Logs { max: Size(const { NonZero::new(50_000_000).unwrap() }) },
        keep: Keep { start: Start::Boot, ready: Some(Ready::Http(HttpProbe { http: ":9100/metrics".parse()?, within: Duration::try_from(30.seconds())? })), ..always()? },
        on: on_box.clone(),
    };
    let minute = Keep { stop: Stop { signal: None, within: Duration::try_from(1.minute())? }, ..always()? };
    let instances = vec![
        Instance {
            category: Category::RelationalDatabase,
            member: Member::Postgres,
            shares: vec![Share::Queue { owner: Owner::Backend { name: Name::try_new("uploads")? } }],
            placed: Placed { id: Some(Id { name: Name::try_new("jobs")? }), form: Form::Machine { on: web.clone(), keep: always()? } },
        },
        Instance {
            category: Category::RelationalDatabase,
            member: Member::Postgres,
            shares: Vec::new(),
            placed: Placed { id: Some(Id { name: Name::try_new("main")? }), form: Form::Machine { on: on_box.clone(), keep: minute } },
        },
    ];
    let processes = vec![
        Run { process: process("portfolio", "web")?, on: BTreeSet::from([web.clone()]), keep: always()? },
        Run { process: process("portfolio", "work")?, on: BTreeSet::from([on_box]), keep: always()? },
        Run { process: process("resize", "work")?, on: BTreeSet::from([web]), keep: always()? },
    ];
    let (com, org) = (ZoneId { domain: Domain::try_new("example.com")? }, ZoneId { domain: Domain::try_new("example.org")? });
    let mut routes = vec![
        Route { zone: com.clone(), target: Target::Process(process("portfolio", "web")?), subdomain: None, path: None },
        Route { zone: com, target: Target::Container(Id { name: Name::try_new("search")? }), subdomain: Some(Domain::try_new("search")?), path: None },
        Route { zone: org, target: Target::Process(process("portfolio", "web")?), subdomain: Some(Domain::try_new("www.app")?), path: Some("/portfolio".parse()?) },
    ];
    routes.sort_by_cached_key(|route| Subject::from(route));
    let want = only("production", Resources { containers: vec![search], daemons: vec![exporter], instances }, processes, routes)?;
    assert_eq!(planned(&production_placed())?, want, "the production golden, self-hosted on a private network");
    Ok(())
}

/// Decision 156: a stated `'cluster'` is refused until the cluster step, and the fleet golden states its `servers`, so nothing else is.
#[test]
fn fleet_golden_is_refused_for_its_cluster() -> Outcome {
    assert_eq!(planned(FLEET)?, Err(nev![unhonored(thing(Kind::Environment, "fleet")?, Field::Scheduling, By::Cluster)]), "the fleet golden");
    Ok(())
}

// --- [PLACEMENT]

/// Decisions 163 and 165: an environment of several machines names its default under `'machine'`, and its control plane under `'cluster'`.
#[rstest]
#[case::no_on_over_two_machines(production_placed().replace(r#""on": "machine:web","#, ""), "production", Field::On, vec![])]
#[case::no_servers_over_three_machines(FLEET.replace(r#""servers": ["machine:one"],"#, ""), "fleet", Field::Servers, vec![(Field::Scheduling, By::Cluster)])]
fn environment_of_several_machines_naming_none_is_refused_by_name(#[case] text: String, #[case] name: &str, #[case] field: Field, #[case] beside: Vec<(Field, By)>) -> Outcome {
    let within = thing(Kind::Environment, name)?;
    let want = beside.into_iter().map(|(other, by)| unhonored(within.clone(), other, by)).chain([unhonored(within.clone(), field, By::Several)]).collect::<Vec<_>>();
    assert_planned_refuses(&text, &want, "decisions 163 and 165");
    Ok(())
}

/// Decision 166: an environment of no machine refuses each thing it would place, each by name, and a part at a vendor needs none.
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

/// Decision 166: a database a derived instance holds names its instance by its request, and a bucket at a vendor's form needs no machine.
#[test]
fn derived_instance_of_no_machine_is_refused_by_its_requests_and_a_vendors_needs_none() -> Outcome {
    let apps = portfolio(r#","needs":{"db":{"postgres":{}},"files":"bucket"},"processes":{"work":{}}"#);
    let text = document("", &apps, r#","forms":["backblaze.b2"]"#);
    let db = Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: "db".parse()? });
    let want = [unhonored(db, Field::Machines, By::NoMachine), unhonored(Subject::Process(process("portfolio", "work")?), Field::Machines, By::NoMachine)];
    assert_planned_refuses(&text, &want, "decision 166");
    Ok(())
}

/// SHAPE 03.5 and DESIGN 08.3[03] with open row 121: with one machine, every thing lands on it, a daemon that states no scope runs under the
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
        logs: Logs { max: Size(const { NonZero::new(50_000_000).unwrap() }) },
        keep: kept(start, Restart::OnFailure)?,
        on: Id { name: Name::try_new("web")? },
    };
    let want = only("production", Resources { containers: Vec::new(), daemons: vec![daemon], instances: Vec::new() }, Vec::new(), Vec::new())?;
    assert_eq!(planned(&text)?, want, "daemon: {scope}");
    Ok(())
}

/// DESIGN 08.2 and 08.3: a machine is Linux, so systemd refuses what it cannot honor of a daemon there, and Docker what it cannot of a container.
#[rstest]
#[case::user_under_user_scope(r#","daemons":[{"id":"daemon:sync","command":["sync"],"scope":"user","user":"backup"}]"#, Kind::Daemon, "sync", Field::User, Supervisor::Systemd)]
#[case::login_under_system_scope(r#","daemons":[{"id":"daemon:sync","command":["sync"],"keep":{"start":"login"}}]"#, Kind::Daemon, "sync", Field::Start, Supervisor::Systemd)]
#[case::container_at_login(r#","containers":[{"id":"container:search","image":"<image>","keep":{"start":"login"}}]"#, Kind::Container, "search", Field::Start, Supervisor::Docker)]
fn field_the_supervisor_of_a_machine_cannot_honor_is_refused(#[case] fields: &str, #[case] kind: Kind, #[case] name: &str, #[case] field: Field, #[case] supervisor: Supervisor) -> Outcome {
    assert_planned_refuses(&document("", "", &format!("{ONE}{fields}")), &[unhonored(thing(kind, name)?, field, By::Supervisor(supervisor))], fields);
    Ok(())
}

/// SHAPE 03.5 and decision 40: a routed process on two machines is refused under `'machine'`, its route stated or derived from one zone and one
/// port, and an unrouted one runs on both.
#[rstest]
#[case::stated_route("", r#","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}]"#, true)]
#[case::derived_route(r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}}]"#, "", true)]
#[case::no_route("", "", false)]
fn process_on_two_machines_is_refused_where_a_route_reaches_it(#[case] zones: &str, #[case] routes: &str, #[case] routed: bool) -> Outcome {
    let rows = r#","place":[{"process":{"app":"app:portfolio","process":"web"},"machine":"machine:web"},{"process":{"app":"app:portfolio","process":"web"},"machine":"machine:box"}]"#;
    let zones = if routes.is_empty() { zones.to_owned() } else { r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.org"}}]"#.to_owned() };
    let text = document(&format!("{NETWORK}{zones}"), &portfolio(r#","processes":{"web":{"port":3000}}"#), &format!(r#"{TWO},"on":"machine:web"{rows}{routes}"#));
    let want = if routed { vec![unhonored(Subject::Process(process("portfolio", "web")?), Field::Place, By::Routed)] } else { Vec::new() };
    assert_planned_refuses(&text, &want, "decision 40");
    Ok(())
}

/// SHAPE 03.5 and decision 176: one process with a port under an account of one zone derives its route at the zone's apex, beside the routes a
/// writer states, and a second zone derives none.
#[rstest]
#[case::one_zone(r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}}]"#, true)]
#[case::two_zones(r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.org"}}]"#, false)]
fn route_derives_from_one_ported_process_under_one_zone(#[case] zones: &str, #[case] derives: bool) -> Outcome {
    let text = document(zones, &portfolio(r#","processes":{"web":{"port":3000},"work":{}}"#), ONE);
    let routes = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.routes).collect::<Vec<_>>());
    let derived = Route { zone: ZoneId { domain: Domain::try_new("example.com")? }, target: Target::Process(process("portfolio", "web")?), subdomain: None, path: None };
    assert_eq!(routes, Ok(if derives { vec![derived] } else { Vec::new() }), "zones: {zones}");
    Ok(())
}

/// Decision 44: parts and processes on two machines with no private network are refused by their environment, and with one they are placed.
#[rstest]
#[case::no_network("", true)]
#[case::network(NETWORK, false)]
fn parts_and_processes_on_two_machines_need_the_accounts_network(#[case] network: &str, #[case] refused: bool) -> Outcome {
    let text = document(network, &portfolio(r#","needs":{"db":{"postgres":{}}}"#), &format!(r#"{TWO},"on":"machine:web","instances":[{{"part":"postgres","id":"instance:main","on":"machine:box"}}]"#));
    let want = if refused { vec![unhonored(thing(Kind::Environment, "production")?, Field::Machines, By::NoNetwork)] } else { Vec::new() };
    assert_planned_refuses(&text, &want, "decision 44");
    Ok(())
}

// --- [FORMS]

/// DESIGN 05 and decisions 110 and 170: under `hosting: 'vendor'` a bucket takes the one vendor of the backend that offers object storage,
/// a value of `forms` takes its category against `hosting`, and `members` serves a category by another member.
#[rstest]
#[case::backblaze_by_hosting("", r#","hosting":"vendor""#, Member::Seaweedfs, Some(zirbana_document::Form::Backblaze))]
#[case::cloudflare_by_forms("", r#","forms":["cloudflare.r2"]"#, Member::Seaweedfs, Some(zirbana_document::Form::Cloudflare))]
#[case::forms_against_vendor_hosting(
    r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}}]"#,
    r#","hosting":"vendor","forms":["cloudflare.r2"]"#,
    Member::Seaweedfs,
    Some(zirbana_document::Form::Cloudflare)
)]
#[case::rustfs_by_members("", r#","members":["rustfs"]"#, Member::Rustfs, None)]
fn bucket_takes_the_form_and_member_its_environment_gives(#[case] zones: &str, #[case] fields: &str, #[case] member: Member, #[case] vendor: Option<zirbana_document::Form>) -> Outcome {
    let text = document(zones, &portfolio(r#","needs":{"files":"bucket"}"#), &format!("{ONE}{fields}"));
    let form = vendor.map_or_else(|| Ok::<_, Refusal>(Form::Machine { on: Id { name: Name::try_new("web")? }, keep: always()? }), |vendor| Ok(Form::Vendor(vendor)))?;
    let files = Share::Bucket { owner: Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: "files".parse()? } };
    let instances = got_instances(&text)?;
    assert_eq!(instances, Ok(vec![(Category::ObjectStorage, member, vec![files], form)]), "fields: {fields}");
    Ok(())
}

/// Each instance placed, by its category, member, shares, and form.
fn got_instances(text: &str) -> Result<Result<Vec<(Category, Member, Vec<Share>, Form)>, NEVec<Refusal>>, Failure> {
    Ok(planned(text)?
        .map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.category, instance.member, instance.shares, instance.placed.form)).collect()))
}

/// Decision 110 and SHAPE 03.2: under `hosting: 'vendor'` a category no vendor of the backend offers, or two offer, is refused by each request.
#[rstest]
#[case::database_no_vendor_offers("", r#""db":{"postgres":{}}"#, "db", By::NoVendor)]
#[case::queue_on_a_database_no_vendor_offers("", r#""jobs":"queue""#, "jobs", By::NoVendor)]
#[case::bucket_two_vendors_offer(r#","zones":[{"cloudflare.zone":{"id":"zone:example.com"}}]"#, r#""files":"bucket""#, "files", By::Vendors)]
fn category_under_vendor_hosting_with_no_one_vendor_is_refused_by_its_request(#[case] zones: &str, #[case] needs: &str, #[case] key: &str, #[case] by: By) -> Outcome {
    let text = document(zones, &portfolio(&format!(r#","needs":{{{needs}}},"processes":{{"work":{{}}}}"#)), &format!(r#"{ONE},"hosting":"vendor""#));
    let owner = Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: key.parse()? });
    assert_planned_refuses(&text, &[unhonored(owner, Field::Hosting, by)], needs);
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

/// Decision 172: an instance at a vendor's form refuses a `keep` it states, and one it leaves out is kept.
#[rstest]
#[case::keep_stated(r#","keep":{"restart":"always"}"#, true)]
#[case::keep_left_out("", false)]
fn instance_at_a_vendor_refuses_its_keep(#[case] keep: &str, #[case] refused: bool) -> Outcome {
    let text = document("", "", &format!(r#"{ONE},"forms":["cloudflare.r2"],"instances":[{{"part":"bucket","id":"instance:files"{keep}}}]"#));
    let want = if refused { vec![unhonored(thing(Kind::Instance, "files")?, Field::Keep, By::Hosted)] } else { Vec::new() };
    assert_planned_refuses(&text, &want, keep);
    Ok(())
}

/// Decision 174 and DESIGN 06.7: an instance's `major` is the one its member's pin names, 19 for PostgreSQL, and another is refused by name.
#[rstest]
#[case::the_catalogs(19, false)]
#[case::one_below(18, true)]
#[case::one_above(20, true)]
fn instance_major_the_catalog_does_not_name_is_refused(#[case] stated: u16, #[case] refused: bool) -> Outcome {
    let text = document("", "", &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:main","major":{stated}}}]"#));
    let want = if refused { vec![unhonored(thing(Kind::Instance, "main")?, Field::Major, By::Catalog)] } else { Vec::new() };
    assert_planned_refuses(&text, &want, &format!("major {stated}"));
    Ok(())
}

/// DESIGN 06.7: each member's major is the first number of its pin's tag, as each pin file states it by hand.
#[rstest]
#[case::postgres(Member::Postgres, 19)]
#[case::valkey(Member::Valkey, 9)]
#[case::seaweedfs(Member::Seaweedfs, 4)]
#[case::rustfs(Member::Rustfs, 1)]
fn member_major_is_its_pins(#[case] member: Member, #[case] want: u16) {
    assert_eq!(major(member).map(NonZero::get), Ok(want), "{member:?}");
}

// --- [INSTANCES]

/// SHAPE 03.2 and decisions 153 and 154: a second instance whose `serves` names an app holds that app's share, and the derived instance holds the
/// rest, both on the environment's one machine.
#[test]
fn second_instance_holds_the_share_of_the_app_it_serves() -> Outcome {
    let apps = [portfolio(r#","needs":{"db":{"postgres":{}}}"#), r#"{"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},"needs":{"db":{"postgres":{}}}}"#.to_owned()].join(",");
    let text = document("", &apps, &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:own","serves":["app:resize"]}}]"#));
    let database = |app: &str| -> Result<Share, Refusal> { Ok(Share::Database { owner: Owner::App { app: Id { name: Name::try_new(app)? }, key: "db".parse()? }, extensions: BTreeSet::new() }) };
    let on_web = || -> Result<Form, Refusal> { Ok(Form::Machine { on: Id { name: Name::try_new("web")? }, keep: always()? }) };
    let placed = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).collect::<Vec<_>>());
    let want = vec![
        Instance { category: Category::RelationalDatabase, member: Member::Postgres, shares: vec![database("portfolio")?], placed: Placed { id: None, form: on_web()? } },
        Instance {
            category: Category::RelationalDatabase,
            member: Member::Postgres,
            shares: vec![database("resize")?],
            placed: Placed { id: Some(Id { name: Name::try_new("own")? }), form: on_web()? },
        },
    ];
    assert_eq!(placed, Ok(want), "decisions 153 and 154");
    Ok(())
}

/// Decisions 153 and 371: an instance whose `serves` names a queue the backend owns holds that queue, and no instance is derived for it.
#[test]
fn instance_serving_a_named_queue_holds_it() -> Outcome {
    let text = document(
        "",
        &portfolio(r#","needs":{"inbox":{"queue":{"name":"uploads"}}}"#),
        &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:main"}},{{"part":"postgres","id":"instance:jobs","serves":[{{"queue":{{"name":"uploads"}}}}]}}]"#),
    );
    let held = planned(&text)?.map(|placed| placed.into_values().flat_map(|placement| placement.resources.instances).map(|instance| (instance.placed.id, instance.shares)).collect::<Vec<_>>());
    let uploads = Share::Queue { owner: Owner::Backend { name: Name::try_new("uploads")? } };
    assert_eq!(held, Ok(vec![(Some(Id { name: Name::try_new("jobs")? }), vec![uploads]), (Some(Id { name: Name::try_new("main")? }), Vec::new())]), "decisions 153 and 371");
    Ok(())
}
