use core::str::FromStr;
use std::path::Path;

use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nebts};
use rstest::rstest;
use zirbana_document::category::Part;
use zirbana_document::environment::{Environment, Scheduling, Target, Visibility, Weekday};
use zirbana_document::definition::DocumentError;
use zirbana_document::error::{By, Field, Refusal, Row, Subject};
use zirbana_document::identity::{Kind, Owner, ProcessReference, Thing, ZoneId};
use zirbana_document::machine::{Capacity, Machine};
use zirbana_document::names::{Domain, Key, Name, VariableName};
use zirbana_document::process::HttpPath;
use zirbana_document::provider::{Form, aws};
use zirbana_document::secret::Secret;
use zirbana_document::source::Sites;

use crate::document::{assert_refusals, assert_refused_at, checked, decode, project, thing};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn backend(local: Option<&str>, environments: &str) -> String {
    const ROOT: &str = r#""forms":["cloudflare.r2"]"#;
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

fn override_row(app: &str) -> Result<Subject, Refusal> { Ok(Subject::from(Row::Override { app: id(&format!("app:{app}"))? })) }

fn address(subdomain: Option<&str>, path: Option<&str>) -> Result<Subject, Refusal> {
    let zone = ZoneId { domain: Domain::try_new("example.com")? };
    Ok(Subject::from(Row::Route { zone, subdomain: subdomain.map(Domain::try_new).transpose()?, path: path.map(str::parse::<HttpPath>).transpose()? }))
}

fn unresolved(subject: Subject, names: Subject, within: Subject) -> Refusal { Refusal::Unresolved { subject, names, within: Box::new(within) } }

// --- [DEFAULTS]

#[test]
fn environment_of_identity_alone_takes_every_default() -> Result<(), Box<dyn core::error::Error>> {
    let project = project(include_str!("../fixtures/definitions/environment-bare/document.json"))?;
    let production = Name::try_new("production")?;
    assert_eq!(project.environment(&production), Some(&Environment { id: id("environment:production")?, scheduling: Scheduling::Machine, apps: None, place: Vec::new(), .. }));
    assert_eq!(project.environment(&Name::try_new("preview")?), None);
    Ok(())
}

// --- [DECODE]

#[rstest]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps", "Given collection was empty")]
#[case::scheduling_as_a_record(r#""scheduling":{"machine":null}"#, "environments[0].scheduling.machine", "invalid type: map, expected a bare word")]
#[case::label_of_two_hyphens(r#""label":"pr--7""#, "environments[0].label", "`pr--7` is not a name")]
#[case::part_of_a_queue(r#""instances":[{"part":"queue","id":"instance:main"}]"#, "environments[0].instances[0].part", "unknown variant `queue`")]
#[case::move_outside_its_words(r#""instances":[{"part":"postgres","id":"instance:main","move":"dump"}]"#, "environments[0].instances[0].move", "unknown variant `dump`")]
#[case::serves_empty(r#""instances":[{"part":"postgres","id":"instance:main","serves":[]}]"#, "environments[0].instances[0].serves", "Given collection was empty")]
#[case::serves_a_queue_of_no_name(
    r#""instances":[{"part":"postgres","id":"instance:main","serves":[{"queue":{"retention":"1d"}}]}]"#,
    "environments[0].instances[0].serves[0]",
    "missing field `name`"
)]
#[case::serves_a_second_key(
    r#""instances":[{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads"},"cache":{}}]}]"#,
    "environments[0].instances[0].serves[0]",
    "invalid length 2, expected an app's identity"
)]
#[case::on_of_no_machine(r#""place":[{"thing":"bucket","on":[]}]"#, "environments[0].place[0].on", "Given collection was empty")]
#[case::on_a_whole_machine(r#""place":[{"thing":"bucket","on":@web}]"#, "environments[0].place[0].on.id", "unknown variant `id`")]
#[case::set_value_holding_a_nul(r#""settings":[{"app":"app:portfolio","values":{"logLevel":"wa\u0000rn"}}]"#, "environments[0].settings[0].values.logLevel", "`wa\0rn` is not text")]
#[case::ssh_user_holding_a_nul(
    r#""machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","user":"de\u0000ploy"}}}]"#,
    "environments[0].machines[0].capacity.ssh.user",
    "`de\0ploy` is not a user name"
)]
#[case::route_path_query(
    r#""routes":[{"target":{"app":"app:portfolio","process":"web"},"path":"/orders?since=latest"}]"#,
    "environments[0].routes[0].path",
    "`/orders?since=latest` is not a route path from `/` without a query string"
)]
#[case::set_key_repeated(r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn","logLevel":"error"}}]"#, "environments[0].settings[0].values", "invalid entry: found duplicate key")]
#[case::window_of_equal_hours(r#""window":{"weekdays":["mon"],"start":3,"end":3}"#, "environments[0].window", "`3 to 3` is not a window")]
#[case::window_past_the_last_hour(r#""window":{"weekdays":["mon"],"start":23,"end":24}"#, "environments[0].window", "`23 to 24` is not a window")]
#[case::window_without_a_weekday(r#""window":{"weekdays":[],"start":23,"end":4}"#, "environments[0].window", "`[]` is not a window")]
#[case::window_weekday_repeated(r#""window":{"weekdays":["sat","sat"],"start":2,"end":4}"#, "environments[0].window.weekdays", "invalid entry: found duplicate value")]
#[case::repeated_machine(r#""machines":[@web],"place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:far","machine:far"]}]"#, "environments[0].place[0].on", "invalid entry: found duplicate value")]
#[case::repeated_app(r#""apps":["app:shop","app:portfolio","app:shop"]"#, "environments[0].apps", "invalid entry: found duplicate value")]
#[case::repeated_queue(r#""instances":[{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}},{"queue":{"name":"uploads"}},{"queue":{"name":"thumbs"}}]}]"#, "environments[0].instances[0].serves", "invalid entry: found duplicate value")]
fn invalid_environment_field_reports_what_it_rejected(#[case] fields: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(&production(fields), path, reason); }

#[test]
fn ssh_defaults_leave_per_machine_values_independent() -> Result<(), Box<dyn core::error::Error>> {
    let project = project(&production(r#""machines":[@web,@box]"#))?;
    let environment = project.environment(&Name::try_new("production")?).ok_or("production")?;
    let machines = environment
        .machines
        .iter()
        .map(|Machine { id, capacity, .. }| match capacity {
            Capacity::Ssh(ssh) => Some((id.name().as_ref(), ssh.host.as_ref(), ssh.user.as_ref(), ssh.port.get())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(machines, [Some(("web", "203.0.113.7", "root", 22)), Some(("box", "box.example.com", "deploy", 22))]);
    Ok(())
}

#[test]
fn maintenance_windows_open_on_the_declared_utc_weekday() -> Result<(), Box<dyn core::error::Error>> {
    let production = r#"[{"id":"environment:production","window":{"weekdays":["mon","sat"],"start":22,"end":4}},
                        {"id":"environment:staging","window":{"weekdays":["sun"],"start":2,"end":4}}]"#;
    let project = project(&backend(None, production))?;
    let expected = [
        (
            "production",
            &[Weekday::Mon, Weekday::Sat][..],
            22,
            4,
            [
                ("2026-12-18T22:00:00Z", false),
                ("2026-12-19T21:59:59Z", false),
                ("2026-12-19T17:00:00-05:00", true),
                ("2026-12-20T03:59:59Z", true),
                ("2026-12-20T04:00:00Z", false),
                ("2026-12-21T03:59:59Z", false),
                ("2026-12-21T22:00:00Z", true),
            ],
        ),
        (
            "staging",
            &[Weekday::Sun][..],
            2,
            4,
            [
                ("2026-12-19T02:00:00Z", false),
                ("2026-12-20T01:59:59Z", false),
                ("2026-12-20T02:00:00Z", true),
                ("2026-12-20T03:59:59Z", true),
                ("2026-12-20T04:00:00Z", false),
                ("2026-12-20T22:00:00Z", false),
                ("2026-12-21T02:00:00Z", false),
            ],
        ),
    ];
    for (environment, weekdays, start, end, observations) in expected {
        let window = project.environment(&Name::try_new(environment)?).and_then(|environment| environment.window.as_ref()).ok_or(environment)?;
        assert_eq!((window.weekdays().iter().copied().collect::<Vec<_>>().as_slice(), window.start(), window.end()), (weekdays, start, end));
        for (timestamp, is_open) in observations {
            assert_eq!(window.is_open(timestamp.parse::<Timestamp>()?), is_open, "{environment} at {timestamp}");
        }
    }
    Ok(())
}

// --- [CHECK]

#[rstest]
#[case::machine_outside_the_environment(
    r#""machines":[@web],"place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:far","machine:web"]}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("portfolio", "work")?)), thing(Kind::Machine, "far")?, production_id()?)])
)]
#[case::container_the_environment_lacks(
    r#""place":[{"thing":"container:search"}]"#,
    || Ok(vec![unresolved(row(Thing::Container(id("container:search")?)), thing(Kind::Container, "search")?, production_id()?)])
)]
#[case::undeclared_process_next_to_the_implied_web(
    r#""place":[{"thing":{"app":"app:docs","process":"web"}},{"thing":{"app":"app:docs","process":"worker"}}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("docs", "worker")?)), Subject::Process(process("docs", "worker")?), thing(Kind::App, "docs")?)])
)]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"place":[{"thing":{"app":"app:portfolio","process":"work"}}]"#,
    || Ok(vec![unresolved(row(Thing::Process(process("portfolio", "work")?)), thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::postgres_at_object_storage(
    r#""place":[{"thing":"postgres","on":{"aws.objectStorage":{"region":"us-east-2"}}}]"#,
    || Ok(vec![Refusal::Unhonored {
        subject: Box::new(row(Thing::Part(Part::Postgres))), field: Field::On,
        by: By::Form(Box::new(Form::AwsObjectStorage(aws::ObjectStorage { region: "us-east-2".to_owned(), credential: None }))),
        within: Box::new(production_id()?)
    }])
)]
#[case::cache_instance_at_object_storage(
    r#""instances":[{"part":"cache","id":"instance:sessions"}],"place":[{"thing":"instance:sessions","on":"cloudflare.r2"}]"#,
    || Ok(vec![Refusal::Unhonored {
        subject: Box::new(row(Thing::Instance(id("instance:sessions")?))), field: Field::On,
        by: By::Form(Box::new(Form::CloudflareR2)), within: Box::new(production_id()?)
    }])
)]
#[case::bucket_at_the_secret_store(
    r#""place":[{"thing":"bucket","on":"doppler.project"}]"#,
    || Ok(vec![Refusal::Unhonored { subject: Box::new(row(Thing::Part(Part::Bucket))), field: Field::On, by: By::Form(Box::new(Form::DopplerProject)), within: Box::new(production_id()?) }])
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
#[case::app_apps_names_and_the_backend_lacks(r#""apps":["app:shop","app:portfolio"]"#, || Ok(vec![unresolved(production_id()?, thing(Kind::App, "shop")?, Subject::Backend)]))]
#[case::app_serves_names_and_the_backend_lacks(
    r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:shop"]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "shop")?, Subject::Backend)])
)]
#[case::app_serves_names_and_apps_leaves_out(
    r#""apps":["app:docs"],"instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio"]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::queue_no_app_requests(
    r#""instances":[{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}},{"queue":{"name":"uploads"}}]}]"#,
    || Ok(vec![unresolved(thing(Kind::Instance, "jobs")?, Subject::Owner(Owner::Backend { name: name("thumbs")? }), Subject::Backend)])
)]
#[case::instance_twice_of_two_parts(
    r#""instances":[{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:main"}]"#,
    || Ok(vec![Refusal::Duplicate { subject: thing(Kind::Instance, "main")?, by: nebts![production_id()?] }])
)]
#[case::override_of_an_app_the_backend_lacks(
    r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#,
    || Ok(vec![unresolved(override_row("shop")?, thing(Kind::App, "shop")?, Subject::Backend)])
)]
#[case::override_of_a_missing_key_and_a_secret(
    r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn","stripeKey":"sk_live","theme":"dark"}}]"#,
    || Ok(vec![
        unresolved(override_row("portfolio")?, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?),
        Refusal::Unhonored { subject: Box::new(override_row("portfolio")?), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret, within: Box::new(production_id()?) },
    ])
)]
#[case::second_override_the_first_of_no_value(
    r#""settings":[{"app":"app:portfolio","values":{}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#,
    || Ok(vec![Refusal::Duplicate { subject: override_row("portfolio")?, by: nebts![production_id()?] }])
)]
fn reference_breaking_a_rule_is_refused_by_what_names_it(#[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    assert_refusals(&production(fields), checked, &want()?, "an app, a queue, an instance, or an override, refused once by what names it");
    Ok(())
}

#[rstest]
#[case::the_root_keys("rootKey", "", || Ok(vec![Refusal::Duplicate {
    subject: Subject::Secret(Secret::Named(VariableName::try_new("ZIRBANA_ROOT_KEY")?)),
    by: nebts![Subject::Backend, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("rootKey")? })],
}]))]
#[case::an_owned_machines_key("machineWeb1Key", r#","machines":[{"id":"machine:web1","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#, || Ok(vec![Refusal::Duplicate {
    subject: Subject::Secret(Secret::Named(VariableName::try_new("ZIRBANA_MACHINE_WEB1_KEY")?)),
    by: nebts![thing(Kind::Machine, "web1")?, Subject::Owner(Owner::App { app: id("app:portfolio")?, key: Key::try_new("machineWeb1Key")? })],
}]))]
fn secret_setting_whose_variable_is_a_key_of_the_engine_is_refused_naming_both(#[case] key: &str, #[case] machines: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    let app = format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"settings":{{"{key}":"secret"}}}}"#);
    let text = format!(r#"{{"schema":"<version>","backend":"tools","forms":["cloudflare.r2"],"apps":[{app}],"environments":[{{"id":"environment:production"{machines}}}]}}"#);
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
    || Ok(vec![Refusal::Unhonored { subject: Box::new(address(None, Some("/work"))?), field: Field::Target, by: By::Port, within: Box::new(production_id()?) }])
)]
#[case::container_the_environment_lacks(r#""routes":[{"target":"container:index"}]"#, || Ok(vec![unresolved(address(None, None)?, thing(Kind::Container, "index")?, production_id()?)]))]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"routes":[{"target":{"app":"app:portfolio","process":"web"}}]"#,
    || Ok(vec![unresolved(address(None, None)?, thing(Kind::App, "portfolio")?, production_id()?)])
)]
#[case::labelled_name_past_sixty_three(
    r#""label":"live","routes":[{"target":"container:search","subdomain":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]"#,
    || {
        let subdomain = "a".repeat(60);
        Ok(vec![Refusal::Unhonored {
            subject: Box::new(address(Some(&subdomain), None)?),
            field: Field::Subdomain,
            by: By::RouteDomain(format!("live-{subdomain}")),
            within: Box::new(production_id()?),
        }])
    }
)]
#[case::private_edge_and_unavailable_target(
    r#""routes":[{"target":"container:missing","path":"/orders","visibility":"private","edge":{"cloudflare.tunnel":{}}}]"#,
    || {
        let subject = address(None, Some("/orders"))?;
        let production = production_id()?;
        Ok(vec![
            unresolved(subject.clone(), thing(Kind::Container, "missing")?, production.clone()),
            Refusal::Unhonored { subject: Box::new(subject), field: Field::Edge, by: By::TunnelAuthority, within: Box::new(production) }
        ])
    }
)]
fn route_breaking_a_rule_is_refused_by_its_address(#[case] routes: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"busybox:1.37.0","port":7700}}],{routes}"#);
    assert_refusals(&production(&fields), checked, &want()?, "a route, named by its zone, its host, and its path");
    Ok(())
}

#[rstest]
#[case::routes_of_no_zone(
    None,
    r#"[{"id":"environment:production","routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"identity"}]}]"#,
    || Ok(vec![Refusal::Unhonored { subject: Box::new(production_id()?), field: Field::Routes, by: By::NoZone, within: Box::new(Subject::Backend) }])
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
fn conflicting_public_hosts_locate_the_routes_across_environments() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","zone":@com,"routes":[
            {"target":"identity","subdomain":"www","path":"/shop"},
            {"target":"identity","subdomain":"staging","path":"/admin"},
            {"target":"identity","subdomain":"api","zone":{"externalZone":{"id":"zone:example.net"}},"path":"/metrics"}]},
        {"id":"environment:preview","zone":@com,"routes":[
            {"target":"identity","subdomain":"www"},
            {"target":{"app":"app:portfolio","process":"web"},"zone":{"externalZone":{"id":"zone:api.example.net"}}}]},
        {"id":"environment:staging","zone":@com,"label":"staging","routes":[
            {"target":{"app":"app:portfolio","process":"web"},"path":"/"}]},
        {"id":"environment:internal","zone":@com,"routes":[
            {"target":"identity","subdomain":"www","visibility":"private"},
            {"target":"identity","subdomain":"api","zone":{"externalZone":{"id":"zone:example.net"}},"visibility":"private"}]}
    ]"#;
    let diagnostics = match project(&backend(None, environments)) {
        Err(DocumentError::Rules { diagnostics, .. }) => Ok(diagnostics),
        outcome => Err(format!("Expected route conflicts, received {outcome:?}")),
    }?;
    let sites = Sites::read(
        br#"[
        [[],"backend.ts",1],
        [["environments",0,"routes",0],"production.ts",8],
        [["environments",0,"routes",1],"production.ts",11],
        [["environments",0,"routes",2],"production.ts",17],
        [["environments",1,"routes",0],"preview.ts",9],
        [["environments",1,"routes",1],"preview.ts",15],
        [["environments",2,"routes"],"staging.ts",12],
        [["environments",3,"routes",0],"internal.ts",5],
        [["environments",3,"routes",1],"internal.ts",6]
    ]"#,
    )?;
    let mut located = diagnostics.into_nonempty_iter().map(|diagnostic| sites.locate(diagnostic)).collect::<NEVec<_>>();
    located.sort_by_key(|diagnostic| diagnostic.refusal.to_string());
    let actual = located
        .iter()
        .map(|diagnostic| {
            (&diagnostic.refusal, diagnostic.site.as_ref().map(|site| (site.0.as_path(), site.1.get())), diagnostic.related.iter().map(|site| (site.0.as_path(), site.1.get())).collect::<Vec<_>>())
        })
        .collect::<Vec<_>>();
    let expected = [
        ("api.example.net", "preview", ("preview.ts", 15), ("production.ts", 17)),
        ("staging.example.com", "staging", ("staging.ts", 12), ("production.ts", 11)),
        ("www.example.com", "preview", ("preview.ts", 9), ("production.ts", 8)),
    ]
    .into_iter()
    .map(|(host, environment, primary, related)| {
        Ok::<_, Refusal>((
            Refusal::Duplicate { subject: Subject::RouteHost { host: Domain::try_new(host)?, visibility: Visibility::Public }, by: nebts![production_id()?, thing(Kind::Environment, environment)?] },
            Some((Path::new(primary.0), primary.1)),
            vec![(Path::new(related.0), related.1)],
        ))
    })
    .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(actual, expected.iter().map(|(refusal, primary, related)| (refusal, *primary, related.clone())).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn route_addresses_respect_the_total_dns_name_limit() -> Result<(), Box<dyn core::error::Error>> {
    let subdomain = "a".repeat(63);
    let zone = format!("{}.{}.{}", "b".repeat(63), "c".repeat(63), "d".repeat(61));
    let declaration = |domain: &str| production(&format!(r#""routes":[{{"target":"identity","subdomain":"{subdomain}","zone":{{"externalZone":{{"id":"zone:{domain}"}}}}}}]"#));
    let accepted = project(&declaration(&zone))?;
    let environment = accepted.environment(&Name::try_new("production")?).ok_or("production")?;
    let route = environment.routes.first().ok_or("the route")?;
    let address = environment.route_address(route)?.ok_or("the route address")?;
    assert_eq!(address.fqdn.as_ref(), format!("{subdomain}.{zone}"));
    assert_eq!(address.fqdn.as_ref().len(), 253);

    let zone = format!("{zone}d");
    let origin = declaration(&zone);
    let diagnostics = match project(&origin) {
        Err(DocumentError::Rules { diagnostics, .. }) => Ok(diagnostics),
        outcome => Err(format!("Expected an overlong hostname refusal, received {outcome:?}")),
    }?;
    let want = Refusal::Unhonored {
        subject: Box::new(Row::Route { zone: format!("zone:{zone}").parse()?, subdomain: Some(Domain::try_new(&subdomain)?), path: None }.into()),
        field: Field::Subdomain,
        by: By::RouteDomain(format!("{subdomain}.{zone}")),
        within: Box::new(production_id()?),
    };
    let sites = Sites::read(
        br#"[
        [[],"backend.ts",1],
        [["environments",0,"routes",0],"routes.ts",31],
        [["environments",0,"routes",0,"subdomain"],"routes.ts",34]
    ]"#,
    )?;
    let found = diagnostics.into_nonempty_iter().map(|diagnostic| sites.locate(diagnostic)).collect::<NEVec<_>>();
    let located = found.iter().map(|diagnostic| (&diagnostic.refusal, diagnostic.site.as_ref().map(|site| (site.0.as_path(), site.1.get())), diagnostic.related.as_slice())).collect::<Vec<_>>();
    assert_eq!(located, [(&want, Some((Path::new("routes.ts"), 34)), &[][..])]);
    Ok(())
}

#[test]
fn labeled_and_unlabeled_environments_keep_their_routes_on_one_zone() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","zone":@com,"machines":[@web,@box],
         "instances":[{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:jobs","serves":["app:portfolio",{"queue":{"name":"uploads","retention":"3d"}}]}],
         "containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700},{"id":"container:scratch","image":"busybox:1.37.0","lifetime":"ephemeral","keep":{"restart":"never"}}],
         "daemons":[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]},
                    {"id":"daemon:exporter","command":["exporter"],"binary":{"file":"./bin/exporter"}}],
         "place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:web","machine:box"],"replicas":3},{"thing":"instance:main","on":"machine:box"},
                  {"thing":"container:search","on":"machine:web"},{"thing":"daemon:net"},{"thing":"bucket","on":"cloudflare.r2"},{"thing":"identity"}],
         "routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":{"app":"app:portfolio","process":"web"},"path":"/shop"},
                   {"target":"container:search","subdomain":"www","path":"/blog"},{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www"},
                   {"target":"identity","subdomain":"login"},{"target":"container:search","subdomain":"auth"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]},
        {"id":"environment:staging","zone":@com,"label":"staging","machines":[@far],
         "containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700}],"daemons":[{"id":"daemon:net","command":["net"]}],
         "routes":[{"target":{"app":"app:portfolio","process":"web"},"path":"/"},{"target":"identity"},{"target":"container:search","subdomain":"auth"},
                   {"target":"container:search","subdomain":"status","zone":{"externalZone":{"id":"zone:example.net"}},"visibility":"private"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"debug"}}]}
    ]"#;
    let document = decode(&backend(Some(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0"}]}"#), environments))?;
    let mut addresses = document
        .environments
        .iter()
        .flat_map(|environment| {
            environment.routes.iter().map(move |route| {
                environment.route_address(route).map(|address| {
                    let address = address.map(|address| address.fqdn.to_string());
                    let target = match &route.target {
                        Target::Process(process) => process.hostname().to_string(),
                        Target::Container(container) => container.to_string(),
                        Target::Identity => "identity".to_owned(),
                    };
                    (environment.id.name().as_ref(), address, route.path.as_ref().map(AsRef::as_ref), target, route.visibility)
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    addresses.sort_unstable();
    let mut expected = [
        ("production", "example.com", None, "portfolio.web", Visibility::Public),
        ("production", "example.com", Some("/shop"), "portfolio.web", Visibility::Public),
        ("production", "www.example.com", Some("/blog"), "container:search", Visibility::Public),
        ("production", "www.example.com", None, "portfolio.web", Visibility::Public),
        ("production", "login.example.com", None, "identity", Visibility::Public),
        ("production", "auth.example.com", None, "container:search", Visibility::Public),
        ("staging", "staging.example.com", Some("/"), "portfolio.web", Visibility::Public),
        ("staging", "auth-staging.example.com", None, "identity", Visibility::Public),
        ("staging", "staging-auth.example.com", None, "container:search", Visibility::Public),
        ("staging", "staging-status.example.net", None, "container:search", Visibility::Private),
    ]
    .map(|(environment, host, path, target, visibility)| (environment, Some(host.to_owned()), path, target.to_owned(), visibility));
    expected.sort_unstable();
    assert_eq!(addresses, expected);
    Ok(())
}
