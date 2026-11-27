use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;

use nonempty_collections::{nebts, nev};
use rstest::rstest;
use zirbana_document::{Binary, Capacity, CommandLine, Container, Daemon, Environment, Instance, Machine, Move, On, Place, Program, Route, Scheduling, Serve, Set, Ssh, Target, Zone};
use zirbana_providers::cloudflare;
use zirbana_types::{
    By, Domain, Duration, Field, Host, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Name, Owner, Part, ProcessReference, Ready, Refusal, Restart, Row, Rule, Secret, Subject, Thing, Vendor, ZoneId,
};

use crate::document::{assert_refusals, assert_refused_at, checked, golden, thing};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn backend(local: Option<&str>, environments: &str) -> String {
    const ROOT: &str = r#""network":"tailscale.tailnet","forms":["cloudflare.r2"]"#;
    const APPS: &str = r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}},
         "settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000},"work":{}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}}
    ]"#;
    const HELD: [(&str, &str); 4] = [
        ("@com", r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#),
        ("@web", r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#),
        ("@box", r#"{"id":"machine:box","capacity":{"ssh":{"host":"box.example.com","user":"deploy"}}}"#),
        ("@far", r#"{"id":"machine:far","capacity":{"ssh":{"host":"203.0.113.9"}}}"#),
    ];
    let environments = HELD.iter().fold(environments.to_owned(), |text, (token, held)| text.replace(token, held));
    let local = local.map(|local| format!(r#""local":{local},"#)).into_iter().collect::<String>();
    format!(r#"{{"schema":"<version>","backend":"tools",{ROOT},{local}"apps":{APPS},"environments":{environments}}}"#)
}

fn production(fields: &str) -> String { backend(None, &format!(r#"[{{"id":"environment:production","zone":@com,{fields}}}]"#)) }

fn name(text: &str) -> Result<Name, Refusal> { Name::try_new(text) }

fn id<T>(identity: &str) -> Result<T, Refusal>
where T: FromStr<Err = Refusal> {
    identity.parse()
}

fn process(app: &str, process: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: id(&format!("app:{app}"))?, process: name(process)? }) }

fn production_id() -> Result<Subject, Refusal> { thing(Kind::Environment, "production") }

fn row(thing: Thing) -> Subject { Subject::from(Row::Place { thing }) }

fn set_row(app: &str) -> Result<Subject, Refusal> { Ok(Subject::from(Row::Set { app: id(&format!("app:{app}"))? })) }

fn address(subdomain: Option<&str>, path: Option<&str>) -> Result<Subject, Refusal> {
    let zone = ZoneId { domain: Domain::try_new("example.com")? };
    Ok(Subject::from(Row::Route { zone, subdomain: subdomain.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()? }))
}

fn unresolved(subject: Subject, names: Subject, within: Subject) -> Refusal { Refusal::Unresolved { subject, names, within: Box::new(within) } }

// --- [GOLDEN]

#[test]
fn environment_of_identity_alone_takes_every_default() -> Result<(), Box<dyn core::error::Error>> {
    let environments = golden(include_str!("../fixtures/environment-bare/document.json"))?.environments;
    assert_eq!(environments, vec![Environment { id: id("environment:production")?, scheduling: Scheduling::Machine, apps: None, place: Vec::new(), .. }], "`'machine'`, every app, nothing placed");
    Ok(())
}

#[test]
fn production_environment_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let (search, exporter, main): (Id<{ Kind::Container }>, Id<{ Kind::Daemon }>, Id<{ Kind::Instance }>) = (id("container:search")?, id("daemon:exporter")?, id("instance:main")?);
    let owned = |machine: &str, host: &str, user: Option<&str>| -> Result<Machine, Refusal> {
        Ok(Machine { id: id(&format!("machine:{machine}"))?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: user.map(str::to_owned) }) })
    };
    let zone = |domain: &str| -> Result<Zone, Refusal> { Ok(Zone::Cloudflare(cloudflare::Zone { id: ZoneId { domain: Domain::try_new(domain)? } })) };
    let on_box = || -> Result<Option<On>, Refusal> { Ok(Some(On::Machines(nev![id("machine:box")?]))) };
    let want = Environment {
        id: id("environment:production")?,
        zone: Some(zone("example.com")?),
        label: Some(name("live")?),
        machines: vec![owned("web", "203.0.113.7", Some("deploy"))?, owned("box", "box.example.com", Some("ops"))?],
        scheduling: Scheduling::Machine,
        instances: vec![
            Instance { part: Part::Postgres, id: main.clone(), major: NonZero::new(19), r#move: Some(Move::Logical), .. },
            Instance { part: Part::Postgres, id: id("instance:jobs")?, serves: Some(nev![Serve::App(id("app:resize")?)]), .. },
        ],
        apps: Some(nev![id("app:portfolio")?, id("app:resize")?]),
        place: vec![
            Place { thing: Thing::Process(process("portfolio", "work")?), on: Some(On::Machines(nev![id("machine:web")?, id("machine:box")?])), replicas: NonZero::new(3) },
            Place { thing: Thing::Container(search.clone()), on: on_box()?, replicas: None },
            Place { thing: Thing::Daemon(exporter.clone()), on: on_box()?, replicas: None },
            Place { thing: Thing::Instance(main), on: on_box()?, replicas: None },
            Place { thing: Thing::Part(Part::Bucket), on: Some(On::Form(Vendor::Cloudflare)), replicas: None },
            Place { thing: Thing::Part(Part::Identity), on: None, replicas: None },
        ],
        routes: vec![
            Route { target: Target::Process(process("portfolio", "web")?), .. },
            Route { target: Target::Container(search.clone()), subdomain: Some(Domain::try_new("search")?), .. },
            Route {
                target: Target::Process(process("portfolio", "web")?),
                subdomain: Some(Domain::try_new("www.app")?),
                path: Some(HttpPath::try_new("/portfolio")?),
                timeout: Some("1m".parse::<Duration>()?),
                zone: Some(zone("example.org")?),
            },
            Route { target: Target::Identity, subdomain: Some(Domain::try_new("login")?), .. },
        ],
        settings: vec![Set { app: id("app:portfolio")?, values: BTreeMap::from([(Key::try_new("logLevel")?, "warn".to_owned())]) }],
        containers: vec![Container {
            id: search,
            image: "<image>".to_owned(),
            keep: Keep { restart: Some(Restart::Always), ready: Some(Ready::Http(HttpProbe { http: Http { port: None, path: HttpPath::try_new("/health")? }, .. })), ..Keep::default() },
            port: NonZero::new(8080),
            on: (),
            ..
        }],
        daemons: vec![Daemon {
            id: exporter,
            command: CommandLine { program: Program::Bare("exporter".to_owned()), arguments: Vec::new() },
            binary: Binary::File("./bin/exporter".to_owned()),
            scope: None,
            keep: Keep {
                restart: Some(Restart::Always),
                ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: "30s".parse::<Duration>()? })),
                ..Keep::default()
            },
            on: (),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/environment-production/document.json"))?.environments, vec![want], "every field of a production environment, as written");
    Ok(())
}

// --- [DECODE]

#[rstest]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps")]
#[case::scheduling_as_a_record(r#""scheduling":{"machine":null}"#, "environments[0].scheduling.machine")]
#[case::label_of_two_hyphens(r#""label":"pr--7""#, "environments[0].label")]
#[case::backblaze_in_forms(r#""forms":["backblaze.b2"]"#, "environments[0].forms[0]")]
#[case::part_of_a_queue(r#""instances":[{"part":"queue","id":"instance:main"}]"#, "environments[0].instances[0].part")]
#[case::move_outside_its_words(r#""instances":[{"part":"postgres","id":"instance:main","move":"dump"}]"#, "environments[0].instances[0].move")]
#[case::serves_empty(r#""instances":[{"part":"postgres","id":"instance:main","serves":[]}]"#, "environments[0].instances[0].serves")]
#[case::serves_a_queue_of_no_name(r#""instances":[{"part":"postgres","id":"instance:main","serves":[{"queue":{"retention":"1d"}}]}]"#, "environments[0].instances[0].serves[0]")]
#[case::serves_a_queue_as_a_list(r#""instances":[{"part":"postgres","id":"instance:main","serves":[{"queue":["uploads"]}]}]"#, "environments[0].instances[0].serves[0].queue")]
#[case::serves_a_second_key(r#""instances":[{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads"},"cache":{}}]}]"#, "environments[0].instances[0].serves[0]")]
#[case::on_of_no_machine(r#""place":[{"thing":"bucket","on":[]}]"#, "environments[0].place[0].on")]
#[case::on_a_whole_machine(r#""place":[{"thing":"bucket","on":@web}]"#, "environments[0].place[0].on")]
#[case::on_backblaze(r#""place":[{"thing":"bucket","on":"backblaze.b2"}]"#, "environments[0].place[0].on")]
#[case::target_a_part_other_than_identity(r#""routes":[{"target":"postgres"}]"#, "environments[0].routes[0].target")]
#[case::set_key_repeated(r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn","logLevel":"error"}}]"#, "environments[0].settings[0].values")]
fn value_outside_its_shape_is_refused_at_its_path(#[case] fields: &str, #[case] path: &str) { assert_refused_at(&production(fields), golden, path, "refused at decode, at its path"); }

// --- [CHECK]

#[rstest]
#[case::machine_outside_named_twice(
    r#""machines":[@web],"place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:far","machine:far"]}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("portfolio", "work")?)), thing(Kind::Machine, "far")?, production_id()?)])
)]
#[case::container_the_environment_lacks(
    r#""place":[{"thing":"container:search"}]"#,
    || Ok(vec![unresolved(row(Thing::Container(id("container:search")?)), thing(Kind::Container, "search")?, production_id()?)])
)]
#[case::implied_web_of_an_app_of_no_processes(
    r#""place":[{"thing":{"app":"app:docs","process":"web"}}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("docs", "web")?)), Subject::Process(process("docs", "web")?), thing(Kind::App, "docs")?)])
)]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"place":[{"thing":{"app":"app:portfolio","process":"work"}}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("portfolio", "work")?)), thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::postgres_at_object_storage(
    r#""place":[{"thing":"postgres","on":"cloudflare.r2"}]"#,
    || Ok(vec![Refusal::Unhonored { subject: row(Thing::Part(Part::Postgres)), field: Field::On, by: By::Form(Vendor::Cloudflare) }])
)]
#[case::cache_instance_at_object_storage(
    r#""instances":[{"part":"cache","id":"instance:sessions"}],"place":[{"thing":"instance:sessions","on":"cloudflare.r2"}]"#,
    || Ok(vec![Refusal::Unhonored { subject: row(Thing::Instance(id("instance:sessions")?)), field: Field::On, by: By::Form(Vendor::Cloudflare) }])
)]
#[case::bucket_at_the_secret_store(
    r#""place":[{"thing":"bucket","on":"doppler.project"}]"#,
    || Ok(vec![Refusal::Unhonored { subject: row(Thing::Part(Part::Bucket)), field: Field::On, by: By::Form(Vendor::Doppler) }])
)]
#[case::one_thing_of_two_rows(
    r#""machines":[@web,@box],"place":[{"thing":"postgres","on":"machine:web"},{"thing":"bucket"},{"thing":"postgres","on":"machine:box"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: row(Thing::Part(Part::Postgres)), by: nebts![production_id()?] }])
)]
fn place_row_breaking_a_rule_is_refused_by_its_row(#[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    assert_refusals(&production(fields), checked, &want()?, "a place row, named by its thing");
    Ok(())
}

#[rstest]
#[case::app_apps_names_twice_and_the_backend_lacks(r#""apps":["app:shop","app:portfolio","app:shop"]"#, || Ok(vec![unresolved(production_id()?, thing(Kind::App, "shop")?, Subject::Backend)]))]
#[case::app_serves_names_and_the_backend_lacks(
    r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:shop"]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "shop")?, Subject::Backend)])
)]
#[case::app_serves_names_and_apps_leaves_out(
    r#""apps":["app:docs"],"instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio"]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::queue_no_app_requests_named_twice(
    r#""instances":[{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}},{"queue":{"name":"uploads"}},{"queue":{"name":"thumbs"}}]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, Subject::Owner(Owner::Backend { name: name("thumbs")? }), Subject::Backend)])
)]
#[case::instance_twice_of_two_parts(
    r#""instances":[{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:main"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: thing(Kind::Instance, "main")?, by: nebts![production_id()?] }])
)]
#[case::set_row_of_an_app_the_backend_lacks(r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#, || Ok(vec![unresolved(set_row("shop")?, thing(Kind::App, "shop")?, Subject::Backend)]))]
#[case::set_row_of_a_missing_key_and_a_secret(
    r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn","stripeKey":"sk_live","theme":"dark"}}]"#,
    || Ok(vec![
        unresolved(set_row("portfolio")?, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?),
        Refusal::Unhonored { subject: set_row("portfolio")?, field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret },
    ])
)]
#[case::second_set_row_the_first_of_no_value(
    r#""settings":[{"app":"app:portfolio","values":{}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#,
    || Ok(vec![Refusal::Duplicate { subject: set_row("portfolio")?, by: nebts![production_id()?] }])
)]
fn reference_breaking_a_rule_is_refused_by_what_names_it(#[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    assert_refusals(&production(fields), checked, &want()?, "an app, a queue, an instance, or a set row, refused once by what names it");
    Ok(())
}

#[rstest]
#[case::the_root_keys("rootKey", "", || Ok(vec![Refusal::Duplicate {
    subject: Subject::Secret(Secret::Named("ZIRBANA_ROOT_KEY".to_owned())),
    by: nebts![Subject::Backend, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("rootKey")? })],
}]))]
#[case::an_owned_machines_key("machineWeb1Key", r#","machines":[{"id":"machine:web1","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#, || Ok(vec![Refusal::Duplicate {
    subject: Subject::Secret(Secret::Named("ZIRBANA_MACHINE_WEB1_KEY".to_owned())),
    by: nebts![thing(Kind::Machine, "web1")?, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("machineWeb1Key")? })],
}]))]
fn secret_setting_whose_variable_is_a_key_of_the_engine_is_refused_naming_both(#[case] key: &str, #[case] machines: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    let app = format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"settings":{{"{key}":"secret"}}}}"#);
    let text =
        format!(r#"{{"schema":"<version>","backend":"tools","network":"tailscale.tailnet","forms":["cloudflare.r2"],"apps":[{app}],"environments":[{{"id":"environment:production"{machines}}}]}}"#);
    assert_refusals(&text, checked, &want()?, "a secret the engine holds itself, stated again by an app's setting");
    Ok(())
}

#[rstest]
#[case::slash_beside_no_path(
    r#""routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"container:search","path":"/"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: address(None, None)?, by: nebts![production_id()?] }])
)]
#[case::directory_and_a_route_under_its_name(
    r#""routes":[{"target":"identity"},{"target":"container:search","subdomain":"auth","path":"/docs"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: address(Some("auth"), None)?, by: nebts![address(Some("auth"), None)?, address(Some("auth"), Some("/docs"))?] }])
)]
#[case::process_of_no_port(
    r#""routes":[{"target":{"app":"app:portfolio","process":"work"},"path":"/work"}]"#,
    || Ok(vec![Refusal::Unhonored { subject: address(None, Some("/work"))?, field: Field::Target, by: By::Port }])
)]
#[case::container_the_environment_lacks(r#""routes":[{"target":"container:index"}]"#, || Ok(vec![unresolved(address(None, None)?, thing(Kind::Container, "index")?, production_id()?)]))]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"routes":[{"target":{"app":"app:portfolio","process":"web"}}]"#,
    || Ok(vec![unresolved(address(None, None)?, thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::labelled_name_past_sixty_three(
    r#""label":"live","routes":[{"target":"container:search","subdomain":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]"#,
    || Ok(vec![Refusal::Value { rule: Rule::Domain, found: format!("live-{}", "a".repeat(60)) }])
)]
fn route_breaking_a_rule_is_refused_by_its_address(#[case] routes: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>","port":7700}}],{routes}"#);
    assert_refusals(&production(&fields), checked, &want()?, "a route, named by its zone, its host, and its path");
    Ok(())
}

#[rstest]
#[case::routes_of_no_zone(
    None,
    r#"[{"id":"environment:production","routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"identity"}]}]"#,
    || Ok(vec![Refusal::Unhonored { subject: production_id()?, field: Field::Routes, by: By::NoZone }])
)]
#[case::subdomain_of_two_environments(
    None,
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www","path":"/shop"}]},
        {"id":"environment:staging","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www"}]}]"#,
    || Ok(vec![Refusal::Duplicate { subject: address(Some("www"), None)?, by: nebts![production_id()?, thing(Kind::Environment, "staging")?] }])
)]
#[case::label_equal_to_a_subdomain(
    None,
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"staging"}]},
        {"id":"environment:staging","zone":@com,"label":"staging","routes":[{"target":{"app":"app:portfolio","process":"web"}}]}]"#,
    || Ok(vec![Refusal::Duplicate { subject: address(Some("staging"), None)?, by: nebts![production_id()?, thing(Kind::Environment, "staging")?] }])
)]
#[case::machine_of_two_environments(
    None,
    r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.99"}}}]}]"#,
    || Ok(vec![Refusal::Duplicate { subject: thing(Kind::Machine, "web")?, by: nebts![Subject::Backend] }])
)]
#[case::environment_twice(
    None,
    r#"[{"id":"environment:production"},{"id":"environment:production"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: production_id()?, by: nebts![Subject::Backend] }])
)]
#[case::daemon_after_a_daemon_of_local(
    Some(r#"{"daemons":[{"id":"daemon:net","command":["net"]}]}"#),
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]}]"#,
    || Ok(vec![unresolved(thing(Kind::Daemon, "sync")?, thing(Kind::Daemon, "net")?, production_id()?)])
)]
fn scope_breaking_a_rule_is_refused_by_that_scope(#[case] local: Option<&str>, #[case] environments: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    assert_refusals(&backend(local, environments), checked, &want()?, "an environment, or the backend over every environment");
    Ok(())
}

#[test]
fn containers_and_daemons_breaking_their_rules_are_refused_each() -> Result<(), Refusal> {
    let fields = r#""containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<other>"},
            {"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"always"}}],
        "daemons":[{"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:vpn"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]},
            {"id":"daemon:c","command":["c"],"after":["daemon:a"]},{"id":"daemon:exporter","command":["exporter"],"binary":{"file":"./bin/node-exporter"}}]"#;
    let cycle = |named: &str| id(&format!("daemon:{named}")).map(|daemon| Refusal::Cycle { daemon });
    let want = [
        Refusal::Duplicate { subject: thing(Kind::Container, "search")?, by: nebts![production_id()?] },
        Refusal::Unhonored { subject: thing(Kind::Container, "scratch")?, field: Field::Restart, by: By::Ephemeral },
        Refusal::Unhonored { subject: thing(Kind::Daemon, "exporter")?, field: Field::Program("exporter".to_owned()), by: By::Upload },
        unresolved(thing(Kind::Daemon, "a")?, thing(Kind::Daemon, "vpn")?, production_id()?),
        cycle("a")?,
        cycle("b")?,
        cycle("c")?,
    ];
    assert_refusals(&production(fields), checked, &want, "a repeated container, an ephemeral one that restarts, an upload of another name, and a ring");
    Ok(())
}

#[test]
fn environments_at_the_edge_of_each_rule_are_kept() {
    let environments = r#"[
        {"id":"environment:production","zone":@com,"machines":[@web,@box],
         "instances":[{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:jobs","serves":["app:portfolio",{"queue":{"name":"uploads","retention":"3d"}}]}],
         "containers":[{"id":"container:search","image":"<image>","port":7700},{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"never"}}],
         "daemons":[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]},
                    {"id":"daemon:exporter","command":["exporter"],"binary":{"file":"./bin/exporter"}}],
         "place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:web","machine:box"],"replicas":3},{"thing":"instance:main","on":"machine:box"},
                  {"thing":"container:search","on":"machine:web"},{"thing":"daemon:net"},{"thing":"bucket","on":"cloudflare.r2"},{"thing":"identity"}],
         "routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":{"app":"app:portfolio","process":"web"},"path":"/shop"},
                   {"target":"container:search","subdomain":"www","path":"/blog"},{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www"},
                   {"target":"identity","subdomain":"login"},{"target":"container:search","subdomain":"auth"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]},
        {"id":"environment:staging","zone":@com,"label":"staging","machines":[@far],
         "containers":[{"id":"container:search","image":"<image>","port":7700}],"daemons":[{"id":"daemon:net","command":["net"]}],
         "routes":[{"target":{"app":"app:portfolio","process":"web"},"path":"/"},{"target":"identity"},{"target":"container:search","subdomain":"auth"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"debug"}}]}
    ]"#;
    assert_refusals(&backend(Some(r#"{"containers":[{"id":"container:search","image":"<image>"}]}"#), environments), checked, &[], "no rule broken");
}
