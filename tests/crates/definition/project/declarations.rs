use core::error::Error;
use std::{collections::BTreeMap, io};

use itertools::Itertools;
use nonempty_collections::{nebts, nev};
use rstest::rstest;
use serde_json::json;
use zirbana::errors::Site;
use zirbana::hosting::ComputeTargets;
use zirbana::machine::{Reach, ServerConnection};
use zirbana::reference::{Address, Collision, Definition, Rewrite};
use zirbana::route::{Issuance, Unprovable};
use zirbana::{Document, values::View};
use zirbana_declarations::{
    Acme, App, Bake, Challenge, Container, Environment, Ingress, Machine, MachineConnection, Process, ReleaseLimits, Rollout, Route, RouteTarget, ScalingTarget, Unnamed, Visibility, Zone, acme, app,
    autoscale, aws, backend, bucket, cache, cloudflare, cluster, container, digitalocean, entrance, environment, external_zone, files, gateway, google, identity, ingress, kubernetes, kv, local,
    machine, machine_pool, node, objective, override_, place, postgres, probe, queue, receive, requests, route, ssh, stream, subnet, volume, vpc,
};
use zirbana_project_tests::document;

use crate::places::Places;

// --- [FIXTURES] ------------------------------------------------------------------------

fn production(change: impl FnOnce(Environment) -> Environment) -> io::Result<Document> { document(&backend("studio").environments(change(environment("production")))) }

fn web() -> Machine { machine("web", ssh("web.internal")) }

fn spare() -> Machine { machine("spare", ssh("spare.internal")) }

fn search() -> Container { container("search", "busybox:1.37.0").port(7700) }

fn open() -> Route { route(search()) }

fn private() -> Route { open().visibility(Visibility::Private) }

fn of_a_customer(route: Route) -> Route { route.zone(external_zone("customer.example")) }

fn proven() -> Acme { acme("ops@example.com") }

fn certified() -> Ingress { ingress(web()).certificates(proven()) }

fn entered(zone: impl Into<Zone>, ingress: Ingress, routes: Vec<Route>) -> io::Result<Document> {
    production(|live| live.zone(zone).machines([web(), spare()]).clusters(cluster("main", kubernetes())).containers(search()).ingress(ingress).routes(routes))
}

fn connection(user: &str, port: u16, private: Option<bool>) -> Result<ServerConnection, Box<dyn Error>> { Ok(ServerConnection { user: user.parse()?, port: port.try_into()?, private }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OBSERVATION]

#[rstest]
#[case::steps_alone(|live: Environment, shop: &App| live.overrides(override_(shop).rollout(Rollout::new().steps(0.5))), false)]
#[case::limits_of_a_step(|live: Environment, shop: &App| live.overrides(override_(shop).rollout(Rollout::new().bake(Bake::new("10m").limits(ReleaseLimits::new().errors(0.01))))), true)]
#[case::range_by_use(|live: Environment, shop: &App| live.place(place(shop).replicas(autoscale(1, 4, ScalingTarget::cpu(0.7)))), true)]
#[case::range_by_waiting_work(|live: Environment, shop: &App| live.place(place(shop).replicas(autoscale(1, 4, ScalingTarget::queue_age("30s")))), false)]
#[case::objective_over_requests(|live: Environment, shop: &App| live.objectives(objective("checkout", requests(shop), 0.99, "30d")), true)]
#[case::objective_over_a_probe(|live: Environment, _: &App| live.objectives(objective("shop", probe("https://shop.example.com", "1m"), 0.99, "30d")), false)]
fn an_environment_collects_once_something_reads_what_it_collects(#[case] change: fn(Environment, &App) -> Environment, #[case] is_observed: bool) -> Result<(), Box<dyn Error>> {
    let shop = app("shop", node("shop")).resources("mail", receive(queue("mail"))).processes("web", Process::new().port(3000).cpus(1));
    let live = environment("production").machines(web()).ingress(ingress(entrance(web(), "203.0.113.7"))).zone(external_zone("example.com")).routes(route(&shop));
    let document = document(&backend("studio").apps(&shop).environments(change(live, &shop)))?;
    assert_eq!(document.environments.iter().map(zirbana::Environment::is_observed).collect_vec(), [is_observed]);
    Ok(())
}

// --- [ROUTES]

#[rstest]
#[case::container(open(), ["example.com", "next.example.com"])]
#[case::subdomain(open().subdomain("www"), ["www.example.com", "next-www.example.com"])]
#[case::identity(route(RouteTarget::identity()), ["auth.example.com", "next-auth.example.com"])]
#[case::another_zone(route(RouteTarget::identity()).subdomain("login").zone(external_zone("example.net")), ["login.example.net", "next-login.example.net"])]
#[case::wildcard(open().subdomain("*"), ["*.example.com", "*.next.example.com"])]
#[case::wildcard_below_a_name(open().subdomain("*.eu"), ["*.eu.example.com", "*.next-eu.example.com"])]
fn a_route_answers_at_its_subdomain_beside_the_label_of_its_environment(#[case] route: Route, #[case] want: [&str; 2]) -> Result<(), Box<dyn Error>> {
    let environments = [environment("production"), environment("staging").label("next")].into_iter().zip([web(), spare()]);
    let environments = environments.map(|(live, machine)| live.zone(external_zone("example.com")).machines(&machine).ingress(ingress(&machine)).containers(search()).routes(&route));
    let document = document(&backend("studio").environments(environments))?;
    let hostnames = document.environments.iter().flat_map(|environment| environment.routes.iter().filter_map(|route| environment.hostname(route).transpose()));
    assert_eq!(hostnames.map_ok(|hostname| hostname.to_string()).collect::<Result<Vec<_>, _>>()?, want);
    Ok(())
}

#[rstest]
#[case::to_the_only_process_that_listens(&[3_000], |live: Environment| live, &[("example.com", "app:shop/process:p3000")])]
#[case::to_none_of_two_that_listen(&[3_000, 4_000], |live: Environment| live.routes(open().subdomain("search")), &[("search.example.com", "container:search")])]
#[case::where_its_own_route_leads(
    &[3_000], |live: Environment| live.routes(route(app("shop", node("shop")).select("p3000")).subdomain("www")), &[("www.example.com", "app:shop/process:p3000")]
)]
#[case::beside_a_route_at_another_host(
    &[3_000], |live: Environment| live.routes(open().subdomain("search")), &[("example.com", "app:shop/process:p3000"), ("search.example.com", "container:search")]
)]
#[case::to_a_route_that_takes_its_host(&[3_000], |live: Environment| live.routes(open().path("/api")), &[("example.com", "container:search")])]
#[case::under_the_label_of_its_environment(&[3_000], |live: Environment| live.label("live"), &[("live.example.com", "app:shop/process:p3000")])]
fn a_zone_leads(#[case] ports: &[u16], #[case] change: fn(Environment) -> Environment, #[case] want: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let shop = ports.iter().fold(app("shop", node("shop")).processes("work", Process::new()), |shop, port| shop.processes(format!("p{port}"), Process::new().port(*port)));
    let live = environment("production").machines(web()).zone(cloudflare::zone("example.com")).ingress(ingress(web())).containers(search());
    let document = document(&backend("studio").apps(shop).environments(change(live)))?;
    let (addressed, _) = View { document: &document, environment: document.environments.first() }.addressed_routes();
    let leading = addressed.iter().filter_map(|(_, routed)| Some((routed.hostname.to_string(), routed.route.target.declared()?.to_string()))).sorted_unstable().collect_vec();
    assert_eq!(leading.iter().map(|(host, target)| (host.as_str(), target.as_str())).collect_vec(), want);
    Ok(())
}

#[rstest]
#[case::no_route(external_zone("example.com"), vec![], &["zone:example.com"])]
#[case::one_of_two_routes_is_public(external_zone("example.com"), vec![route(RouteTarget::identity()), route(RouteTarget::identity()).visibility(Visibility::Private)], &["zone:example.com"])]
#[case::a_private_hostname_in_a_zone_of_somebody_else(external_zone("example.com"), vec![private()], &[])]
#[case::a_private_hostname_has_its_records_at_the_provider(cloudflare::zone("example.com"), vec![private(), of_a_customer(open())], &["zone:customer.example", "zone:example.com"])]
fn served_zones_hold_a_public_hostname_or_the_records_of_a_private_one(#[case] zone: impl Into<Zone>, #[case] routes: Vec<Route>, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let document = entered(zone, ingress(web()), routes)?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = View { document: &document, environment: Some(environment) }.addressed_routes();
    let served = environment.served_zones(addressed.iter().map(|(_, route)| route)).into_iter().map(|zone| zone.id().to_string()).sorted().collect_vec();
    assert_eq!(served, want);
    Ok(())
}

#[rstest]
#[case::a_name(certified(), vec![open()], &[("example.com", "http")])]
#[case::a_name_beside_a_wildcard(certified(), vec![open(), open().subdomain("*")], &[("*.example.com", "zone:example.com"), ("example.com", "zone:example.com")])]
#[case::a_name_beside_the_wildcard_of_a_tunnel(certified(), vec![open(), open().subdomain("*").edge(cloudflare::tunnel())], &[("example.com", "http")])]
#[case::a_customer_beside_a_wildcard(certified(), vec![open().subdomain("*"), of_a_customer(open())], &[("*.example.com", "zone:example.com"), ("customer.example", "http")])]
#[case::several_entrances(ingress([web(), spare()]).certificates(proven()), vec![open(), of_a_customer(open())], &[("customer.example", "zone:example.com"), ("example.com", "zone:example.com")])]
#[case::a_gateway_beside_a_machine(ingress((web(), gateway(cluster("main", kubernetes()), "public", "https"))).certificates(proven()), vec![open()], &[("example.com", "zone:example.com")])]
#[case::a_tunnel(certified(), vec![open().edge(cloudflare::tunnel())], &[])]
#[case::a_stated_zone(
    ingress(web()).certificates(proven().challenge(cloudflare::zone("example.net"))), vec![open(), of_a_customer(open())],
    &[("customer.example", "zone:example.net"), ("example.com", "zone:example.com")]
)]
#[case::private_in_a_zone_of_the_team(certified(), vec![private()], &[("example.com", "zone:example.com")])]
#[case::private_in_any_other_zone(certified(), vec![of_a_customer(private())], &[("customer.example", "private")])]
#[case::private_without_records(ingress(web()).certificates(proven().challenge(Challenge::http())), vec![private()], &[("example.com", "private")])]
#[case::public_and_private_at_one_hostname(certified(), vec![open(), private()], &[("example.com", "http")])]
#[case::without_an_account(ingress(web()), vec![open(), private(), open().subdomain("open")], &[("example.com", "private")])]
fn each_hostname_gets_its_certificate_in_one_way(#[case] ingress: Ingress, #[case] routes: Vec<Route>, #[case] want: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let document = entered(cloudflare::zone("example.com"), ingress, routes)?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = View { document: &document, environment: Some(environment) }.addressed_routes();
    let issued = environment.certificates(addressed.iter().map(|(_, route)| route)).into_iter().map(|(hostname, issuance)| {
        let way = match issuance? {
            Issuance::Http(_) => "http".to_owned(),
            Issuance::Dns(_, zone) => zone.id().to_string(),
            Issuance::Private => "private".to_owned(),
        };
        Ok((hostname.to_string(), way))
    });
    let issued = issued.collect::<Result<Vec<_>, Unprovable>>()?;
    assert_eq!(issued.iter().map(|(hostname, way)| (hostname.as_str(), way.as_str())).collect_vec(), want);
    Ok(())
}

// --- [MACHINES]

#[test]
fn a_renamed_pool_keeps_its_members_when_its_definition_is_compiled_again() -> Result<(), Box<dyn Error>> {
    let droplet = digitalocean::droplet("s-2vcpu-4gb").region("fra1").launch(digitalocean::Launch::new("ubuntu-26-04-x64"));
    let pool = machine_pool("burst", droplet, 2).connection(MachineConnection::new().user("deploy")).aliases("machine-pool:spare");
    let once = production(|live| live.machine_pools(pool))?;
    let members = |document: &Document| {
        let machines = document.environments.iter().flat_map(|environment| &environment.machines);
        machines.map(|machine| (machine.id.to_string(), machine.options.aliases.iter().join(", "))).collect_vec()
    };
    assert_eq!(members(&once), [1, 2].map(|number| (format!("machine:burst-{number}"), format!("machine:spare-{number}"))));
    assert_eq!(members(&once.clone().compile()?.into_document()), members(&once));
    Ok(())
}

#[rstest]
#[case::reached_over_ssh(web(), Reach::Direct(&"web.internal".parse()?, connection("root", 22, None)?))]
#[case::priced(machine("web", digitalocean::droplet("s")), Reach::Priced)]
#[case::bought(
    machine("web", digitalocean::droplet("s").region("r").launch(digitalocean::Launch::new("i"))).connection(MachineConnection::new().user("deploy")),
    Reach::Created(connection("deploy", 22, Some(false))?)
)]
#[case::found(
    machine("web", digitalocean::droplet("s")).existing("1").connection(MachineConnection::new().user("deploy").port(2222).private(true)),
    Reach::Found(connection("deploy", 2222, Some(true))?)
)]
#[case::bought_at_google(
    machine("web", google::compute("p", "z", "m").launch(google::Launch::new("i").subnetwork("n"))).connection(MachineConnection::new().user("deploy")),
    Reach::Created(connection("deploy", 22, Some(true))?)
)]
fn machine_origin_and_capacity_determine_ssh_access(#[case] stated: Machine, #[case] expected: Reach<'_>) -> Result<(), Box<dyn Error>> {
    let document = production(|live| live.machines(stated))?;
    assert_eq!(document.environments.iter().flat_map(|environment| &environment.machines).map(zirbana::machine::Machine::reach).collect_vec(), [expected]);
    Ok(())
}

#[rstest]
#[case::by_the_network(aws::Launch::new("ami-1"), &[22], &[80])]
#[case::by_its_own_groups(aws::Launch::new("ami-1").security_groups("sg-1"), &[], &[])]
fn network_rules_open_ports_for_machines_without_security_groups(#[case] launch: aws::Launch, #[case] logins: &[u16], #[case] public: &[u16]) -> Result<(), Box<dyn Error>> {
    let web = machine("web", aws::ec2("t3.small", "us-east-1").launch(launch)).connection(MachineConnection::new().user("ubuntu"));
    let members = subnet("10.0.0.0/24").location("us-east-1a").machines(&web);
    let main = vpc("main", "10.0.0.0/16").provider(aws::vpc("us-east-1")).operators("203.0.113.7/32").subnets(members);
    let document = production(|live| live.machines(&web).networks(main).ingress(ingress(&web)))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let vpc = environment.networks.first().ok_or("the network")?;
    let ssh = environment.public_ssh(vpc).map(|(_, port)| port.get()).collect_vec();
    let ports = environment.ingress_ports(vpc, environment.ingress.as_ref()).collect_vec();
    assert_eq!((ssh.as_slice(), ports.as_slice()), (logins, public));
    Ok(())
}

// --- [WORKLOADS]

#[test]
fn workloads_run_where_their_own_rule_their_app_or_their_programs_say() -> Result<(), Box<dyn Error>> {
    let (pages, shared) = (volume("pages").size("1 GiB"), volume("shared"));
    let (serving, working) = (Process::new().mounts("/pages", &pages).mounts("/shared", &shared), Process::new().mounts("/shared", &shared));
    let shop = app("shop", node("shop")).processes("web", serving).processes("work", working);
    let main = cluster("main", kubernetes());
    let live = environment("production").machines(web()).clusters(&main).volumes([&pages, &shared]).place([place(&shop).on(&main), place(shop.select("work")).on(web())]);
    let document = document(&backend("studio").apps((&shop, app("docs", node("docs")))).environments(live))?;
    let view = View { document: &document, environment: document.environments.first() };
    let targets = |workload: &&str| workload.parse::<Address>().map(|address| view.targets(&address.into()));
    let found = ["app:shop/process:web", "app:shop/process:work", "volume:pages", "volume:shared", "app:docs/process:web"].iter().map(targets).collect::<Result<Vec<_>, _>>()?;
    let (cluster, machine) = (ComputeTargets::Cluster("cluster:main".parse()?), ComputeTargets::Machines(nebts!["machine:web".parse()?]));
    assert_eq!(found, [Some(&cluster), Some(&machine), Some(&cluster), None, None]);
    Ok(())
}

#[test]
fn messages_use_the_named_database_or_the_only_database() -> io::Result<()> {
    let (only, other, jobs) = (postgres(), postgres(), queue("jobs"));
    let one = app("one", node("one")).resources("db", only).resources("sent", &jobs).resources("log", stream());
    let two = app("two", node("two")).resources("db", postgres()).resources("other", &other).resources("log", stream());
    let two = two.resources("got", receive(&jobs).database(&other)).resources("kept", stream().database(&other));
    let document = document(&backend("studio").apps((one, two)))?;
    let published = document.apps.iter().flat_map(|app| app.resources.keys().filter_map(move |key| Some((app.id.name().as_ref(), key.as_ref(), app.publishing_database(key)?.as_ref()))));
    assert_eq!(published.collect_vec(), [("one", "log", "db"), ("one", "sent", "db"), ("two", "got", "other"), ("two", "kept", "other")]);
    Ok(())
}

#[test]
fn file_servers_receive_only_public_identity_urls() -> io::Result<()> {
    let site = app("site", files("site")).resources("db", postgres()).resources("files", bucket(Unnamed)).resources("cache", cache()).resources("kv", kv());
    let site = site.resources("log", stream()).resources("jobs", queue(Unnamed)).resources("login", identity().callback("/login")).resources("api", identity());
    let document = document(&backend("studio").apps(site))?;
    let variables = document.apps.iter().flat_map(zirbana::App::connections).flat_map(|(_, connection)| connection.fields).map(|field| field.variable.to_string());
    let sensitive = variables.filter(|name| ["PASSWORD", "SECRET", "_URL"].iter().any(|word| name.contains(word))).collect_vec();
    assert_eq!(sensitive, ["ZIRBANA_API_DISCOVERY_URL", "ZIRBANA_API_JWKS_URL", "ZIRBANA_LOGIN_DISCOVERY_URL", "ZIRBANA_LOGIN_JWKS_URL"]);
    Ok(())
}

// --- [ADDRESSES]

#[rstest]
#[case::a_resource_with_its_app("app:store/database:main", "app:shop/database:db")]
#[case::a_resource_under_the_former_name_of_its_app("app:store/cache:pages", "app:shop/cache:views")]
#[case::an_operation("operation/app:store/database:main", "operation/app:shop/database:db")]
#[case::a_copy_in_a_renamed_cluster("app:store/process:web/cluster:main/replica:2", "app:shop/process:web/cluster:apps/replica:2")]
#[case::another_app_whose_name_begins_alike("app:store-2/database:main", "app:store-2/database:main")]
fn a_recorded_address_follows_each_rename_above_it(#[case] former: &str, #[case] current: &str) -> Result<(), Box<dyn Error>> {
    let shop = app("shop", node("shop")).aliases("app:store").resources("db", postgres().aliases("app:shop/database:main")).resources("views", cache().aliases("app:store/cache:pages"));
    let live = environment("production").clusters(cluster("apps", kubernetes()).aliases("cluster:main"));
    let document = document(&backend("studio").apps(shop).environments(live))?;
    let renames = View { document: &document, environment: document.environments.first() }.renames();
    assert_eq!(renames.current(&former.parse()?).to_string(), current);
    Ok(())
}

#[test]
fn a_rename_refuses_two_records_that_would_share_one_address() -> Result<(), Box<dyn Error>> {
    let document = document(&backend("studio").apps(app("shop", node("shop")).aliases("app:store")))?;
    let recorded = BTreeMap::from([("app:store".parse::<Address>()?, 0_u32), ("app:shop".parse()?, 1)]);
    let renames = View { document: &document, environment: None }.renames();
    let renamed = renames.apply(|renaming| Rewrite::<Definition>::rewritten(recorded, renaming));
    assert_eq!(renamed, Err(Collision { key: "app:shop".to_owned() }));
    Ok(())
}

#[test]
fn a_resource_changes_its_owner_when_another_app_takes_it() -> Result<(), Box<dyn Error>> {
    let orders = app("orders", node("orders")).aliases("app:shop").resources("db", postgres());
    let notes = app("notes", node("notes")).resources("pages", kv()).resources("texts", kv().aliases("app:notes/kv:drafts"));
    let cart = app("cart", node("cart")).resources("sessions", kv().aliases("app:notes/kv:sessions")).resources("carts", kv().aliases("app:shop/kv:carts"));
    let document = document(&backend("studio").apps([orders, notes, cart.resources("media", bucket(Unnamed).aliases("bucket:media"))]))?;
    let renames = View { document: &document, environment: None }.renames();
    let changes_owner = |address: &&str| address.parse::<Address>().is_ok_and(|address| renames.changes_owner(&address));
    let kept = ["app:shop/database:db", "app:notes/kv:drafts", "app:notes/kv:pages"];
    let taken = ["app:notes/kv:sessions", "app:shop/kv:carts", "bucket:media"];
    assert_eq!(kept.into_iter().chain(taken).filter(changes_owner).collect_vec(), taken, "a resource of an app that goes on, one of a renamed app, and a shared one");
    Ok(())
}

#[rstest]
#[case::on_this_computer(None, ["local.containers[0]", ""])]
#[case::in_an_environment(Some("production"), ["environments[0].containers[0]", "environments[0]"])]
fn diagnostics_point_to_the_declaration_or_its_enclosing_scope(#[case] within: Option<&str>, #[case] want: [&str; 2]) -> Result<(), Box<dyn Error>> {
    let document = document(&backend("studio").local(local().containers(search())).environments(environment("production").containers(search())))?;
    let (_, places) = Places::of(&json!(document));
    let scope = document.environments.iter().find(|environment| within == Some(environment.id.name().as_ref()));
    let refused = |subject: &str| subject.parse::<Address>().map(|address| Site::from(address).refuse("is refused"));
    let located = places.map()?.locate(&document, scope, nev![refused("container:search")?, refused("instance:main-app-shop-db")?]);
    assert_eq!(located.iter().filter_map(|found| places.found(found.position.as_ref())).map(ToString::to_string).collect_vec(), want);
    Ok(())
}
