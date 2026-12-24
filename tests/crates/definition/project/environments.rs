use core::str::FromStr;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use zirbana::diagnostics::{SourceMap, SourcePosition};
use zirbana::environment::{Environment, Scheduling, Weekday};
use zirbana::errors::InvalidValue;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::route::{Target, Visibility};
use zirbana_project_tests::{assert_refused, checked, decode, project};

use crate::assert_refused_at;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn backend(local: Option<&str>, environments: &str) -> String {
    const ROOT: &str = r#""hosted":["cloudflare.r2"]"#;
    const APPS: &str = r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"resources":{"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}},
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

fn id<T>(identity: &str) -> Result<T, InvalidValue>
where T: FromStr<Err = InvalidValue> {
    identity.parse()
}

fn line(site: &SourcePosition) -> (&str, u32) { (site.0.to_str().unwrap_or_default(), site.1.get()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFAULTS]

#[test]
fn environment_of_identity_alone_takes_every_default() -> Result<(), Box<dyn core::error::Error>> {
    let project = project(include_str!("../../../fixtures/definitions/environment-bare/document.json"))?;
    let production = Name::try_new("production")?;
    assert_eq!(project.document().environment(&production), Some(&Environment { id: id("environment:production")?, scheduling: Scheduling::Machine, apps: None, place: Vec::new(), .. }));
    assert_eq!(project.document().environment(&Name::try_new("preview")?), None);
    Ok(())
}

// --- [DECODE]

#[rstest]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps", "Given collection was empty")]
#[case::scheduling_as_a_record(r#""scheduling":{"machine":null}"#, "environments[0].scheduling.machine", "invalid type: map, expected a bare word")]
#[case::label_of_two_hyphens(r#""label":"pr--7""#, "environments[0].label", "`pr--7` is not a name")]
#[case::part_of_a_queue(r#""instances":[{"service":"queue","id":"instance:main"}]"#, "environments[0].instances[0].service", "unknown variant `queue`")]
#[case::move_outside_its_words(r#""instances":[{"service":"postgres","id":"instance:main","move":"dump"}]"#, "environments[0].instances[0].move", "unknown variant `dump`")]
#[case::serves_empty(r#""instances":[{"service":"postgres","id":"instance:main","serves":[]}]"#, "environments[0].instances[0].serves", "Given collection was empty")]
#[case::serves_a_queue_of_no_name(
    r#""instances":[{"service":"postgres","id":"instance:main","serves":[{"queue":{"retention":"1d"}}]}]"#,
    "environments[0].instances[0].serves[0]",
    "missing field `name`"
)]
#[case::serves_a_second_key(
    r#""instances":[{"service":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads"},"cache":{}}]}]"#,
    "environments[0].instances[0].serves[0]",
    "invalid length 2, expected an app's identity"
)]
#[case::on_of_no_machine(r#""place":[{"workload":"bucket","on":[]}]"#, "environments[0].place[0].on", "Given collection was empty")]
#[case::on_a_whole_machine(r#""place":[{"workload":"bucket","on":@web}]"#, "environments[0].place[0].on.id", "unknown variant `id`")]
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
#[case::repeated_machine(
    r#""machines":[@web],"place":[{"workload":{"app":"app:portfolio","process":"work"},"on":["machine:far","machine:far"]}]"#,
    "environments[0].place[0].on",
    "invalid entry: found duplicate value"
)]
#[case::repeated_app(r#""apps":["app:shop","app:portfolio","app:shop"]"#, "environments[0].apps", "invalid entry: found duplicate value")]
#[case::repeated_queue(
    r#""instances":[{"service":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}},{"queue":{"name":"uploads"}},{"queue":{"name":"thumbs"}}]}]"#,
    "environments[0].instances[0].serves",
    "invalid entry: found duplicate value"
)]
fn invalid_environment_field_reports_what_it_rejected(#[case] fields: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(&production(fields), path, reason); }

#[test]
fn ssh_defaults_leave_per_machine_values_independent() -> Result<(), Box<dyn core::error::Error>> {
    let project = project(&production(r#""machines":[@web,@box]"#))?;
    let environment = project.document().environment(&Name::try_new("production")?).ok_or("production")?;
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
        let window = project.document().environment(&Name::try_new(environment)?).and_then(|environment| environment.window.as_ref()).ok_or(environment)?;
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
    r#""machines":[@web],"place":[{"workload":{"app":"app:portfolio","process":"work"},"on":["machine:far","machine:web"]}]"#,
    &["`environment:production` place[0].on"]
)]
#[case::jump_through_a_machine_outside_the_environment(
    r#""machines":[{"id":"machine:near","capacity":{"ssh":{"host":"near.internal"}},"connection":{"jump":"machine:far"}}]"#,
    &["`machine:near` connection.jump"]
)]
#[case::jumps_leading_back(
    r#""machines":[{"id":"machine:near","capacity":{"ssh":{"host":"near.internal"}},"connection":{"jump":"machine:far"}},
                 {"id":"machine:far","capacity":{"ssh":{"host":"far.internal"}},"connection":{"jump":"machine:near"}}]"#,
    &["`machine:near` connection.jump", "`machine:far` connection.jump"]
)]
#[case::container_the_environment_lacks(
    r#""place":[{"workload":"container:search"}]"#,
    &["`environment:production` place[0].workload"]
)]
#[case::undeclared_process_next_to_the_implied_web(
    r#""place":[{"workload":{"app":"app:docs","process":"web"}},{"workload":{"app":"app:docs","process":"worker"}}]"#,
    &["`environment:production` place[1].workload"]
)]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"place":[{"workload":{"app":"app:portfolio","process":"work"}}]"#,
    &["`environment:production` place[0].workload"]
)]
#[case::postgres_at_object_storage(
    r#""place":[{"workload":"postgres","on":{"aws.objectStorage":{"region":"us-east-2"}}}]"#,
    &["`environment:production` place[0].on"]
)]
#[case::cache_instance_at_object_storage(
    r#""instances":[{"service":"cache","id":"instance:sessions"}],"place":[{"workload":"instance:sessions","on":"cloudflare.r2"}]"#,
    &["`environment:production` place[0].on"]
)]
#[case::bucket_at_the_secret_store(
    r#""place":[{"workload":"bucket","on":"doppler.project"}]"#,
    &["`environment:production` place[0].on"]
)]
#[case::one_thing_of_two_rows(
    r#""machines":[@web,@box],"place":[{"workload":"postgres","on":"machine:web"},{"workload":"bucket"},{"workload":"postgres","on":"machine:box"}]"#,
    &["`environment:production` place[2] <- `environment:production` place[0]"]
)]
fn place_row_breaking_a_rule_is_refused_by_its_row(#[case] fields: &str, #[case] want: &[&str]) -> Result<(), DocumentError> {
    assert_refused(checked(&production(fields))?, want, "a place row, named by its workload");
    Ok(())
}

#[rstest]
#[case::app_apps_names_and_the_backend_lacks(r#""apps":["app:shop","app:portfolio"]"#, &["`environment:production` apps[0]"])]
#[case::app_serves_names_and_the_backend_lacks(
    r#""instances":[{"service":"postgres","id":"instance:jobs","serves":["app:shop"]}]"#,
    &["`environment:production` instances[0].serves[0]"]
)]
#[case::app_serves_names_and_apps_leaves_out(
    r#""apps":["app:docs"],"instances":[{"service":"postgres","id":"instance:jobs","serves":["app:portfolio"]}]"#,
    &["`environment:production` instances[0].serves[0]"]
)]
#[case::queue_no_app_requests(
    r#""instances":[{"service":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}},{"queue":{"name":"uploads"}}]}]"#,
    &["`environment:production` instances[0].serves[0]"]
)]
#[case::instance_twice_of_two_parts(
    r#""instances":[{"service":"postgres","id":"instance:main"},{"service":"cache","id":"instance:main"}]"#,
    &["`environment:production` instances[1] <- `environment:production` instances[0]"]
)]
#[case::override_of_an_app_the_backend_lacks(
    r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#,
    &["`environment:production` settings[0].app"]
)]
#[case::override_of_a_missing_key_and_a_secret(
    r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn","stripeKey":"sk_live","theme":"dark"}}]"#,
    &["`environment:production` settings[0].values.stripeKey", "`environment:production` settings[0].values.theme"]
)]
#[case::second_override_the_first_of_no_value(
    r#""settings":[{"app":"app:portfolio","values":{}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#,
    &["`environment:production` settings[1] <- `environment:production` settings[0]"]
)]
#[case::certificate_directory_over_http(
    r#""machines":[@web],"ingress":{"machine":"machine:web","certificates":{"email":"ops@example.com","directory":"http://ca.example.com/directory"}}"#,
    &["`environment:production` ingress.certificates.directory"]
)]
fn reference_breaking_a_rule_is_refused_by_what_names_it(#[case] fields: &str, #[case] want: &[&str]) -> Result<(), DocumentError> {
    assert_refused(checked(&production(fields))?, want, "an app, a queue, an instance, or an override, refused once by what names it");
    Ok(())
}

#[rstest]
#[case::slash_beside_no_path(
    r#""routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"container:search","path":"/"}]"#,
    &["`environment:production` routes[1] <- `environment:production` routes[0]"]
)]
#[case::directory_and_a_route_under_its_name(
    r#""routes":[{"target":"identity"},{"target":"container:search","subdomain":"auth","path":"/docs"}]"#,
    &["`environment:production` routes[1] <- `environment:production` routes[0]"]
)]
#[case::process_of_no_port(
    r#""routes":[{"target":{"app":"app:portfolio","process":"work"},"path":"/work"}]"#,
    &["`environment:production` routes[0].target"]
)]
#[case::container_the_environment_lacks(r#""routes":[{"target":"container:index"}]"#, &["`environment:production` routes[0].target"])]
#[case::process_of_an_app_apps_leaves_out(
    r#""apps":["app:docs"],"routes":[{"target":{"app":"app:portfolio","process":"web"}}]"#,
    &["`environment:production` routes[0].target"]
)]
#[case::labelled_name_past_sixty_three(
    r#""label":"live","routes":[{"target":"container:search","subdomain":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]"#,
    &["`environment:production` routes[0].subdomain"]
)]
#[case::private_edge_and_unavailable_target(
    r#""routes":[{"target":"container:missing","path":"/orders","visibility":"private","edge":{"cloudflare.tunnel":{}}}]"#,
    &["`environment:production` routes[0].edge", "`environment:production` routes[0].target"]
)]
fn route_breaking_a_rule_is_refused_by_its_address(#[case] routes: &str, #[case] want: &[&str]) -> Result<(), DocumentError> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"busybox:1.37.0","port":7700}}],{routes}"#);
    assert_refused(checked(&production(&fields))?, want, "a route, named by its zone, its host, and its path");
    Ok(())
}

#[rstest]
#[case::routes_of_no_zone(
    None,
    r#"[{"id":"environment:production","routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"identity"}]}]"#,
    &["`environment:production` routes[0].zone", "`environment:production` routes[1].zone"]
)]
#[case::machine_of_two_environments(
    None,
    r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.99"}}}]}]"#,
    &["`environment:staging` machines[0] <- `environment:production` machines[0]"]
)]
#[case::environment_twice(
    None,
    r#"[{"id":"environment:production"},{"id":"environment:production"}]"#,
    &["the backend environments[1] <- the backend environments[0]"]
)]
#[case::daemon_after_a_daemon_of_local(
    Some(r#"{"daemons":[{"id":"daemon:net","command":["net"]}]}"#),
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]}]"#,
    &["`environment:production` daemons[0].after"]
)]
fn scope_breaking_a_rule_is_refused_by_that_scope(#[case] local: Option<&str>, #[case] environments: &str, #[case] want: &[&str]) -> Result<(), DocumentError> {
    assert_refused(checked(&backend(local, environments))?, want, "an environment, or the backend over every environment");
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
    let Err(DocumentError::Rules { document, refusals }) = project(&backend(None, environments)) else { return Err("the hosts were accepted".into()) };
    let sites = SourceMap::read(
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
    let located = sites.locate(&document, None, refusals);
    let actual = located.iter().map(|diagnostic| (diagnostic.position.as_ref().map(line), diagnostic.related.iter().map(line).collect::<Vec<_>>())).sorted_unstable().collect::<Vec<_>>();
    let expected = [("preview.ts", 9, "production.ts", 8), ("preview.ts", 15, "production.ts", 17), ("staging.ts", 12, "production.ts", 11)]
        .map(|(file, at, other, related)| (Some((file, at)), vec![(other, related)]));
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn route_addresses_respect_the_total_dns_name_limit() -> Result<(), Box<dyn core::error::Error>> {
    let subdomain = "a".repeat(63);
    let zone = format!("{}.{}.{}", "b".repeat(63), "c".repeat(63), "d".repeat(61));
    let declaration = |domain: &str| production(&format!(r#""routes":[{{"target":"identity","subdomain":"{subdomain}","zone":{{"externalZone":{{"id":"zone:{domain}"}}}}}}]"#));
    let accepted = project(&declaration(&zone))?;
    let environment = accepted.document().environment(&Name::try_new("production")?).ok_or("production")?;
    let route = environment.routes.first().ok_or("the route")?;
    let address = environment.route_address(route)?.ok_or("the route address")?;
    assert_eq!(address.fqdn.as_ref(), format!("{subdomain}.{zone}"));
    assert_eq!(address.fqdn.as_ref().len(), 253);

    let zone = format!("{zone}d");
    let origin = declaration(&zone);
    let Err(DocumentError::Rules { document, refusals }) = project(&origin) else { return Err("the overlong host was accepted".into()) };
    let sites = SourceMap::read(
        br#"[
        [[],"backend.ts",1],
        [["environments",0,"routes",0],"routes.ts",31],
        [["environments",0,"routes",0,"subdomain"],"routes.ts",34]
    ]"#,
    )?;
    let located = sites.locate(&document, None, refusals);
    let found = located.iter().map(|diagnostic| (diagnostic.position.as_ref().map(line), diagnostic.related.len())).collect::<Vec<_>>();
    assert_eq!(found, [(Some(("routes.ts", 34)), 0)]);
    Ok(())
}

#[test]
fn labeled_and_unlabeled_environments_keep_their_routes_on_one_zone() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","zone":@com,"machines":[@web,@box],
         "instances":[{"service":"postgres","id":"instance:main"},{"service":"postgres","id":"instance:jobs","serves":["app:portfolio",{"queue":{"name":"uploads","retention":"3d"}}]}],
         "containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700},{"id":"container:scratch","image":"busybox:1.37.0","lifetime":"ephemeral","keep":{"restart":"never"}}],
         "daemons":[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]},
                    {"id":"daemon:exporter","command":["exporter"],"binary":{"file":"./bin/exporter"}}],
         "place":[{"workload":{"app":"app:portfolio","process":"work"},"on":["machine:web","machine:box"],"replicas":3},{"workload":"instance:main","on":"machine:box"},
                  {"workload":"container:search","on":"machine:web"},{"workload":"daemon:net"},{"workload":"bucket","on":"cloudflare.r2"},{"workload":"identity"}],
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
