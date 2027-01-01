use core::error::Error;
use std::{collections::BTreeMap, io};

use itertools::Itertools;
use nonempty_collections::{nebts, nev};
use rstest::rstest;
use serde_json::json;
use zirbana::errors::Site;
use zirbana::hosting::ComputeTargets;
use zirbana::machine::{Reach, ServerConnection};
use zirbana::reference::{Address, Collision, Definition, Rewrite, Rewriter};
use zirbana::resource::connection::Connection;
use zirbana::route::Issuance;
use zirbana::{Document, View};
use zirbana_declarations::{
    Acme, App, Bake, Binding, Capacity, Challenge, Container, Environment, Exposure, ExternalEndpoint, ExternalEndpointFields, Ingress, Machine, MachineConnection, Postgres, PostgresLimits, Process,
    ReleaseLimits, Rollout, Route, RouteTarget, ScalingTarget, SchemaAuthority, Unnamed, Zone, acme, app, autoscale, aws, azure, backend, bucket, cache, cloudflare, cluster, container, digitalocean,
    entrance, environment, external_zone, files, gateway, google, granted, identity, ingress, kubernetes, kv, local, machine, machine_pool, node, objective, override_, place, postgres, probe, queue,
    receive, requests, route, ssh, stream, subnet, volume, vpc,
};
use zirbana_project_tests::document;

use crate::places::Places;

// --- [FIXTURES] ------------------------------------------------------------------------

fn production(change: impl FnOnce(Environment) -> Environment) -> io::Result<Document> { document(&backend("studio").environments(change(environment("production")))) }
fn web() -> Machine { machine("web", ssh("web.internal")) }
fn spare() -> Machine { machine("spare", ssh("spare.internal")) }
fn search() -> Container { container("search", "busybox:1.37.0").port(7700) }
fn open() -> Route { route(search()) }
fn private() -> Route { open().exposure(Exposure::private()) }
fn of_a_customer(route: Route) -> Route { route.zone(external_zone("customer.example")) }
fn proven() -> Acme { acme("ops@example.com") }
fn certified() -> Ingress { ingress(web()).certificates(proven()) }
fn connection(user: &str, port: u16, private: Option<bool>) -> Result<ServerConnection, Box<dyn Error>> { Ok(ServerConnection { user: user.parse()?, port: port.try_into()?, private }) }
fn elsewhere(schema: SchemaAuthority) -> Binding { Binding::endpoint(ExternalEndpoint::new(ExternalEndpointFields::new().url("postgresql://shop@db.example/ledger"), "billing").schema(schema)) }

fn entered(zone: impl Into<Zone>, ingress: Ingress, routes: Vec<Route>) -> io::Result<Document> {
    production(|live| live.zone(zone).machines([web(), spare()]).clusters(cluster("main", kubernetes())).containers(search()).ingress(ingress).routes(routes))
}

fn demanding() -> Postgres {
    let limits = PostgresLimits::new().reserved_connections(4).temp_files(0.2).unused_space(0.3);
    postgres().structure("./sql").extensions("vector").settings("work_mem", "9MB").limits(limits).max_staleness("10s")
}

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
#[case::to_the_only_process_that_listens(&[3_000], |live: Environment| live, &["example.com `app:shop/process:p3000`"])]
#[case::to_none_of_two_that_listen(&[3_000, 4_000], |live: Environment| live.routes(open().subdomain("search")), &["search.example.com `container:search`"])]
#[case::where_its_own_route_leads(
    &[3_000], |live: Environment| live.routes(route(app("shop", node("shop")).select("p3000")).subdomain("www")), &["www.example.com `app:shop/process:p3000`"]
)]
#[case::beside_a_route_at_another_host(
    &[3_000], |live: Environment| live.routes(open().subdomain("search")), &["example.com `app:shop/process:p3000`", "search.example.com `container:search`"]
)]
#[case::to_a_route_that_takes_its_host(&[3_000], |live: Environment| live.routes(open().path("/api")), &["example.com `container:search`"])]
#[case::under_the_label_of_its_environment(&[3_000], |live: Environment| live.label("next"), &["next.example.com `app:shop/process:p3000`"])]
#[case::to_a_subdomain_under_a_label(&[], |live: Environment| live.label("next").routes(open().subdomain("www")), &["next-www.example.com `container:search`"])]
#[case::to_everything_under_a_label(&[], |live: Environment| live.label("next").routes(open().subdomain("*")), &["*.next.example.com `container:search`"])]
#[case::to_everything_below_a_name(&[], |live: Environment| live.label("next").routes(open().subdomain("*.eu")), &["*.next-eu.example.com `container:search`"])]
#[case::to_the_identity_provider(&[], |live: Environment| live.label("next").routes(route(RouteTarget::identity())), &["next-auth.example.com `identity`"])]
#[case::beside_a_zone_of_a_route(
    &[], |live: Environment| live.label("next").routes(route(RouteTarget::identity()).subdomain("login").zone(external_zone("example.net"))), &["next-login.example.net `identity`"]
)]
fn a_zone_leads(#[case] ports: &[u16], #[case] change: fn(Environment) -> Environment, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let shop = ports.iter().fold(app("shop", node("shop")).processes("work", Process::new()), |shop, port| shop.processes(format!("p{port}"), Process::new().port(*port)));
    let live = environment("production").machines(web()).zone(cloudflare::zone("example.com")).ingress(ingress(web())).containers(search());
    let document = document(&backend("studio").apps(shop).environments(change(live)))?;
    let view = View::new(&document, document.environments.first().ok_or("the environment")?);
    assert_eq!(view.routes().map(|routed| format!("{} {}", routed.hostname, routed.route.target)).sorted_unstable().collect_vec(), want);
    Ok(())
}

#[rstest]
#[case::no_route(external_zone("example.com"), vec![], &["zone:example.com"])]
#[case::one_of_two_routes_is_public(external_zone("example.com"), vec![route(RouteTarget::identity()), route(RouteTarget::identity()).exposure(Exposure::private())], &["zone:example.com"])]
#[case::a_private_hostname_in_a_zone_of_somebody_else(external_zone("example.com"), vec![private()], &[])]
#[case::a_private_hostname_has_its_records_at_the_provider(cloudflare::zone("example.com"), vec![private(), of_a_customer(open())], &["zone:customer.example", "zone:example.com"])]
fn served_zones_hold_a_public_hostname_or_the_records_of_a_private_one(#[case] zone: impl Into<Zone>, #[case] routes: Vec<Route>, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let document = entered(zone, ingress(web()), routes)?;
    let environment = document.environments.first().ok_or("the environment")?;
    let served = View::new(&document, environment).served_zones().into_iter().map(|zone| zone.id().to_string()).sorted().collect_vec();
    assert_eq!(served, want);
    Ok(())
}

#[rstest]
#[case::a_name(certified(), vec![open()], &[("example.com", "http")])]
#[case::a_name_beside_a_wildcard(certified(), vec![open(), open().subdomain("*")], &[("*.example.com", "zone:example.com"), ("example.com", "zone:example.com")])]
#[case::a_name_beside_the_wildcard_of_a_tunnel(certified(), vec![open(), open().subdomain("*").exposure(cloudflare::tunnel())], &[("example.com", "http")])]
#[case::a_customer_beside_a_wildcard(certified(), vec![open().subdomain("*"), of_a_customer(open())], &[("*.example.com", "zone:example.com"), ("customer.example", "http")])]
#[case::several_entrances(ingress([web(), spare()]).certificates(proven()), vec![open(), of_a_customer(open())], &[("customer.example", "zone:example.com"), ("example.com", "zone:example.com")])]
#[case::a_gateway_beside_a_machine(ingress((web(), gateway(cluster("main", kubernetes()), "public", "https"))).certificates(proven()), vec![open()], &[("example.com", "zone:example.com")])]
#[case::a_tunnel(certified(), vec![open().exposure(cloudflare::tunnel())], &[])]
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
    let view = View::new(&document, environment);
    let hostnames = view.routes().map(|routed| &routed.hostname).sorted_unstable().dedup();
    let issued = hostnames.filter_map(|hostname| {
        let way = match view.issuance(hostname)? {
            Issuance::Http(_) => "http".to_owned(),
            Issuance::Dns(_, zone) => zone.id().to_string(),
            Issuance::Private => "private".to_owned(),
        };
        Some((hostname.to_string(), way))
    });
    let issued = issued.collect_vec();
    assert_eq!(issued.iter().map(|(hostname, way)| (hostname.as_str(), way.as_str())).collect_vec(), want);
    Ok(())
}

// --- [SCOPES]

#[rstest]
#[case::where_one_side_leaves_the_account_open(cloudflare::zone("example.com"), cloudflare::zone("example.com").account("shop"), true)]
#[case::under_another_account(cloudflare::zone("example.com").account("mail"), cloudflare::zone("example.com").account("shop"), false)]
#[case::under_another_credential(cloudflare::zone("example.com"), cloudflare::zone("example.com").credential("SHOP"), false)]
#[case::in_another_resource_group(azure::dns("example.com", "s", "mail"), azure::dns("example.com", "s", "shop"), false)]
fn a_zone_keeps_its_place(#[case] former: impl Into<Zone>, #[case] next: impl Into<Zone>, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    let declared = |zone: Zone| production(|live| live.zone(zone))?.environments.into_iter().find_map(|live| live.zone).ok_or_else(|| io::Error::other("the zone"));
    let (former, next) = (declared(former.into())?, declared(next.into())?);
    assert_eq!(former.provider_scope().zip(next.provider_scope()).map(|(former, next)| former.shares_place(next)), Some(want));
    Ok(())
}

#[rstest]
#[case::where_one_side_leaves_the_region_open(digitalocean::droplet("s-1vcpu-1gb"), digitalocean::droplet("s-2vcpu-4gb").region("fra1"), true)]
#[case::in_another_region(digitalocean::droplet("s-1vcpu-1gb").region("nyc3"), digitalocean::droplet("s-1vcpu-1gb").region("fra1"), false)]
#[case::where_one_side_leaves_the_zone_open(aws::ec2("t4g.small", "eu-central-1"), aws::ec2("t4g.small", "eu-central-1").zone("eu-central-1a"), true)]
#[case::in_another_zone(aws::ec2("t4g.small", "eu-central-1").zone("eu-central-1b"), aws::ec2("t4g.small", "eu-central-1").zone("eu-central-1a"), false)]
#[case::at_another_provider(digitalocean::droplet("s-1vcpu-1gb"), aws::ec2("t4g.small", "eu-central-1"), false)]
fn a_server_keeps_its_location(#[case] former: impl Into<Capacity>, #[case] next: impl Into<Capacity>, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    let document = production(|live| live.machines([machine("former", former), machine("next", next)]))?;
    let [former, next] = document.environments.iter().flat_map(|live| &live.machines).collect_array().ok_or("both machines")?;
    assert_eq!(former.capacity.shares_location(&next.capacity), want);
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
    assert_eq!(members(&once.clone().compile()?), members(&once));
    Ok(())
}

#[test]
fn a_member_that_a_subnet_names_stands_there_alone_when_its_pool_has_moved() -> Result<(), Box<dyn Error>> {
    let droplet = digitalocean::droplet("s-2vcpu-4gb").region("fra1").launch(digitalocean::Launch::new("ubuntu-26-04-x64"));
    let pool = machine_pool("burst", droplet, 2).connection(MachineConnection::new().user("deploy"));
    let subnets = [subnet("10.0.0.0/24"), subnet("10.0.1.0/24").machines(&pool)];
    let main = vpc("main", "10.0.0.0/16").provider(digitalocean::vpc("fra1")).operators("203.0.113.7/32").subnets(subnets);
    let document = production(|live| live.machine_pools(&pool).networks(main))?;
    let mut moved = document.environments.into_iter().next().ok_or("the environment")?;
    let former = moved.networks.iter_mut().flat_map(|network| &mut network.subnets).find(|subnet| subnet.machines.is_empty()).ok_or("the former subnet")?;
    former.machines.insert("machine:burst-2".parse()?);
    let ranges = moved.machines.iter().map(|machine| moved.subnets_for(machine).map(|(_, subnet)| subnet.cidr.to_string()).collect_vec()).collect_vec();
    assert_eq!(ranges, [["10.0.1.0/24"], ["10.0.0.0/24"]]);
    Ok(())
}

#[test]
fn azure_reads_the_names_of_a_place_in_any_letter_case() -> Result<(), Box<dyn Error>> {
    let capacity = |subscription: &str, region: &str, group: &str| {
        let document = production(|live| live.machines(machine("web", azure::virtual_machine(subscription, region, "B1s").resource_group(group))))?;
        Ok::<_, io::Error>(document.environments.into_iter().flat_map(|environment| environment.machines).map(|machine| machine.capacity).collect_vec())
    };
    assert_eq!(capacity("5B1F-A", "WestUS2", "Shop")?, capacity("5b1f-a", "westus2", "shop")?);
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
#[case::bought_at_an_azure_interface(
    machine("web", azure::virtual_machine("s", "westus2", "B1s").resource_group("g").launch(azure::Launch::new(azure::Image::id("i")).network_interface("nic")))
        .connection(MachineConnection::new().user("deploy")),
    Reach::Created(connection("deploy", 22, None)?)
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

#[rstest]
#[case::its_address("machine:web", true)]
#[case::an_address_below_it("machine:web/ingress", false)]
#[case::the_address_of_another_kind("volume:web", false)]
#[case::the_address_of_another_machine("machine:edge", false)]
fn an_address_finds_the_declaration_it_names_alone(#[case] address: Address, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    let document = production(|live| live.machines(web()).volumes(volume("web")))?;
    let view = View::new(&document, document.environments.first().ok_or("the environment")?);
    assert_eq!(view.find::<zirbana::machine::Machine>(&address).is_some(), want, "{address}");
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
    let view = View::new(&document, document.environments.first().ok_or("the environment")?);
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
    let published = document.apps.iter().flat_map(zirbana::App::connections);
    let published = published.filter_map(|connection| Some((connection.app.id.name().as_ref(), connection.key.as_ref(), connection.database()?.key.as_ref())));
    assert_eq!(published.collect_vec(), [("one", "log", "db"), ("one", "sent", "db"), ("two", "got", "other"), ("two", "kept", "other")]);
    Ok(())
}

#[test]
fn file_servers_receive_only_public_identity_urls() -> io::Result<()> {
    let site = app("site", files("site")).resources("db", postgres()).resources("files", bucket(Unnamed)).resources("cache", cache()).resources("kv", kv());
    let site = site.resources("log", stream()).resources("jobs", queue(Unnamed)).resources("login", identity().callback("/login")).resources("api", identity());
    let document = document(&backend("studio").apps(site))?;
    let variables = document.apps.iter().flat_map(zirbana::App::connections).flat_map(Connection::fields).map(|field| field.variable.to_string());
    let sensitive = variables.filter(|name| ["PASSWORD", "SECRET", "_URL"].iter().any(|word| name.contains(word))).collect_vec();
    assert_eq!(sensitive, ["ZIRBANA_API_DISCOVERY_URL", "ZIRBANA_API_JWKS_URL", "ZIRBANA_LOGIN_DISCOVERY_URL", "ZIRBANA_LOGIN_JWKS_URL"]);
    Ok(())
}

// --- [ADDRESSES]

#[rstest]
#[case::a_resource_with_its_app("app:store/database:main", "app:shop/database:db", false)]
#[case::a_resource_under_the_former_name_of_its_app("app:store/cache:pages", "app:shop/cache:views", false)]
#[case::an_operation("operation/app:store/database:main", "operation/app:shop/database:db", false)]
#[case::a_copy_in_a_renamed_cluster("app:store/process:web/cluster:main/replica:2", "app:shop/process:web/cluster:apps/replica:2", false)]
#[case::another_app_whose_name_begins_alike("app:store-2/database:main", "app:store-2/database:main", false)]
#[case::a_resource_that_another_app_takes("app:notes/kv:sessions", "app:cart/kv:sessions", true)]
#[case::a_resource_that_another_app_takes_from_a_renamed_one("app:store/kv:carts", "app:cart/kv:carts", true)]
#[case::a_shared_resource_that_an_app_takes("bucket:media", "app:cart/bucket:media", true)]
fn a_recorded_address_follows_each_rename_above_it_also_to_another_owner(#[case] former: &str, #[case] current: &str, #[case] is_passed: bool) -> Result<(), Box<dyn Error>> {
    let shop = app("shop", node("shop")).aliases("app:store").resources("db", postgres().aliases("app:shop/database:main")).resources("views", cache().aliases("app:store/cache:pages"));
    let cart = app("cart", node("cart")).resources("sessions", kv().aliases("app:notes/kv:sessions")).resources("carts", kv().aliases("app:store/kv:carts"));
    let apps = [shop, app("notes", node("notes")), cart.resources("media", bucket(Unnamed).aliases("bucket:media"))];
    let live = environment("production").clusters(cluster("apps", kubernetes()).aliases("cluster:main"));
    let document = document(&backend("studio").apps(apps).environments(live))?;
    let renames = View::new(&document, document.environments.first().ok_or("the environment")?).renames();
    let recorded = former.parse()?;
    let (is_changed, _) = renames.apply(|renaming| renaming.changes_owner(&recorded))?;
    assert_eq!((renames.current(&recorded).to_string().as_str(), is_changed), (current, is_passed));
    Ok(())
}

#[test]
fn a_rename_refuses_two_records_that_would_share_one_address() -> Result<(), Box<dyn Error>> {
    let document = document(&backend("studio").apps(app("shop", node("shop")).aliases("app:store")))?;
    let recorded = BTreeMap::from([("app:store".parse::<Address>()?, 0_u32), ("app:shop".parse()?, 1)]);
    let renames = View::local(&document).renames();
    let renamed = renames.apply(|renaming| Rewrite::<Definition>::rewritten(recorded, renaming));
    assert_eq!(renamed, Err(Collision { key: "app:shop".to_owned() }));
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

// --- [BINDINGS]

#[rstest]
#[case::made_by_somebody_on_its_own_server(demanding(), Binding::existing("ledger"), None, &["extensions", "limits.tempFiles", "limits.unusedSpace", "settings", "structure"])]
#[case::taken_over(demanding(), Binding::adopt("ledger"), None, &[])]
#[case::lent_by_another_environment(
    demanding(), granted::database("ledger/production/app:api/database:db").into(),
    Some("ledger/production"), &["extensions", "limits.tempFiles", "limits.unusedSpace", "maxStaleness", "settings", "structure"]
)]
#[case::read_elsewhere(
    demanding(), elsewhere(SchemaAuthority::Read),
    Some("billing"), &["extensions", "limits.reservedConnections", "limits.tempFiles", "limits.unusedSpace", "maxStaleness", "settings", "structure"]
)]
#[case::reconciled_elsewhere(
    demanding(), elsewhere(SchemaAuthority::Reconcile), Some("billing"), &["limits.reservedConnections", "limits.tempFiles", "limits.unusedSpace", "maxStaleness"]
)]
#[case::elsewhere_with_nothing_but_defaults(postgres(), elsewhere(SchemaAuthority::Read), None, &[])]
fn a_bound_database_names_what_has_no_effect_there_and_who_runs_its_server(
    #[case] database: Postgres,
    #[case] binding: Binding,
    #[case] owner: Option<&str>,
    #[case] fields: &[&str],
) -> Result<(), Box<dyn Error>> {
    let shop = app("shop", node("shop")).resources("db", database);
    let document = document(&backend("studio").apps(&shop).environments(environment("production").overrides(override_(&shop).resources("db", binding))))?;
    let view = View::new(&document, document.environments.first().ok_or("the environment")?);
    let unapplied = view.unapplied().map(|(database, owner, fields)| (database.to_string(), owner.map(|owner| owner.to_string()), fields.into_iter().collect_vec()));
    let want = fields.first().map(|_| ("app:shop/database:db".to_owned(), owner.map(str::to_owned), fields.to_vec()));
    assert_eq!(unapplied.collect_vec(), want.into_iter().collect_vec());
    Ok(())
}
