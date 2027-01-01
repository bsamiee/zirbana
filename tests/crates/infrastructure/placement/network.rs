use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_declarations::digitalocean::{Launch, droplet};
use zirbana_declarations::{App, Backend, Environment, Expression, MachineConnection, Place, Process, ProcessRun, Public, Replicas, ResourceKind, Standbys, Unnamed, VolumeAccess};
use zirbana_declarations::{app, aws, bucket, cloudflare, cluster, ingress, instance, k3s, machine_pool, node, place, postgres, queue, receive, route, shared_filesystem, volume};
use zirbana_placement::inventory::{Availability, Resource};
use zirbana_placement::placement::Placement;
use zirbana_placement::scheduling::proxy;
use zirbana_placement::{MachineConflict, PlacementConflict, PlanError, UnsuitableReason};

use crate::{Failure, Fleet, copies, of_machine, office, on, production, program, refusals, server, studio, waking, web};

// --- [FIXTURES] ------------------------------------------------------------------------

fn joined() -> Environment { production(["box", "web"]).networks(office(["box", "web"])) }
fn files() -> Address { Address::from(&literal!(Id<Volume>, "files")) }
fn at(program: &str, machine: &str) -> Place { place(app(program, node(program)).select("web")).on(server(machine)) }

fn storing(production: Environment) -> Backend {
    let shop = app("shop", node("shop")).resources("db", postgres());
    studio(production.place((at("shop", "web"), place(ResourceKind::Postgres).on(server("box"))))).apps(shop)
}

fn repeating(production: Environment) -> Backend {
    let shop = app("shop", node("shop")).resources("db", postgres());
    studio(production.place(at("shop", "web")).instances(instance(ResourceKind::Postgres, "main").standbys(Standbys::new(1)))).apps(shop)
}

fn calling(production: Environment) -> Backend {
    let api = program("api", Process::new().port(8_080));
    studio(production).apps([app("shop", node("shop")).resources("api", &api), api])
}

fn sleeping(production: Environment, rule: Place) -> Backend {
    let mail = app("mail", node("mail")).resources("mail", receive(queue("mail")));
    let main = instance(ResourceKind::Postgres, "main");
    studio(production.place((rule.replicas(waking()), place(&main).on(server("box")))).instances(main)).apps(mail)
}

fn relaying(production: Environment, sending: zirbana_declarations::Instance, rule: Option<Place>) -> Backend {
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("mail", queue("mail"));
    let blog = app("blog", node("blog")).resources("mail", receive(queue("mail")));
    let rules = [at("shop", "web"), at("blog", "box"), place(ResourceKind::Postgres).on(server("box"))].into_iter().chain(rule);
    studio(production.place(rules).instances(sending.serves(&shop))).apps([shop, blog])
}

fn mounting(production: Environment) -> Backend {
    let media = shared_filesystem("media", aws::efs("eu-central-1").subnets("subnet-1"));
    let files = volume("files").storage(&media).access(VolumeAccess::shared());
    let shop = program("shop", Process::new().mounts("/media", &files));
    studio(production.place(at("shop", "web")).shared_filesystems(media).volumes(files)).apps(shop)
}

fn reading(production: Environment, address: fn(&App) -> Expression<Public>) -> Backend {
    let api = program("api", Process::new().port(8_080));
    let shop = program("shop", Process::new().env("API", address(&api)));
    studio(production.place([at("api", "box"), at("shop", "web")])).apps([api, shop])
}

fn entered(production: Environment) -> Backend {
    let shop = program("shop", Process::new().port(3_000));
    let production = production.zone(cloudflare::zone("example.com")).ingress(ingress([server("box"), server("web")])).routes(route(&shop));
    studio(production.place(at("shop", "web"))).apps(shop)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PATHS]

#[rstest]
#[case::its_database(storing, "app:shop/process:web", "instance:main-app-shop-db", &["main-app-shop-db"])]
#[case::every_server_with_standbys(repeating, "app:shop/process:web", "instance:main", &["main"])]
#[case::its_queue_to_wake(|production: Environment| sleeping(production, at("mail", "web")), "app:mail/process:web", "instance:main", &["main"])]
#[case::its_queue_to_wake_in_a_cluster(
    |production: Environment| {
        let main = cluster("main", k3s("v1.37.4+k3s1", server("web")));
        sleeping(production.clusters(&main), place(app("mail", node("mail"))).on(main))
    },
    "app:mail/process:web", "instance:main", &[]
)]
#[case::the_receiver_of_what_it_relays(
    |production: Environment| relaying(production, instance(ResourceKind::Postgres, "primary"), Some(place(instance(ResourceKind::Postgres, "primary")).on(server("web")))),
    "instance:primary", "instance:main-app-blog-mail", &["main-app-blog-mail"]
)]
#[case::the_receiver_of_what_it_relays_for_a_supplier(
    |production: Environment| relaying(production, instance(ResourceKind::Postgres, "primary").hosted(aws::rds("eu-west-1", "db.t4g.medium")), None),
    "app:shop/process:web", "instance:main-app-blog-mail", &["main-app-blog-mail"]
)]
#[case::the_filesystem_of_a_supplier(mounting, "app:shop/process:web", "shared-filesystem:media", &[])]
#[case::a_program_it_calls(|production: Environment| calling(production.place([at("shop", "web"), at("api", "box")])), "app:shop/process:web", "app:api/process:web", &[])]
#[case::a_program_at_its_private_address(|production: Environment| reading(production, |api| api.select("web").url()), "app:shop/process:web", "app:api/process:web", &[])]
#[case::every_entrance_that_leads_to_it(entered, "app:shop/process:web", "machine:box", &[])]
fn a_workload_has_to_reach(#[case] declared: fn(Environment) -> Backend, #[case] workload: Address, #[case] destination: Address, #[case] servers: &[&str]) -> Result<(), Failure> {
    let machines = ["box", "web"];
    let paths = |conflicts: Vec<PlacementConflict>| {
        conflicts.into_iter().filter(|conflict| matches!(of_machine(conflict), Some(MachineConflict::Unreachable { workload: from, .. }) if *from == workload)).collect_vec()
    };
    let unreached = vec![MachineConflict::Unreachable { workload: workload.clone(), destination, is_running: true }.on(&literal!(Name, "web"))];

    let joined = Fleet::new(&declared(production(machines).networks(office(machines))))?;
    let placement = joined.clone().unaddressed().placed()?;
    assert_eq!(placement.refused, BTreeMap::new());
    assert_eq!([joined.admission(&placement), paths(joined.unaddressed().admission(&placement))], [Vec::new(), unreached.clone()], "before the machines have an address");
    let crossed = [literal!(Id<Machine>, "web"), literal!(Id<Machine>, "box")];
    let connected = placement.connections().into_iter().flat_map(|(ends, servers)| servers.into_iter().map(move |server| (ends, server.to_string()))).collect_vec();
    assert_eq!(connected, servers.iter().map(|server| (crossed.each_ref(), (*server).to_owned())).collect_vec());

    assert_eq!(paths(refusals(Fleet::new(&declared(production(machines)))?.placed())?), unreached, "without a network");
    Ok(())
}

#[test]
fn a_machine_that_is_admitted_alone_waits_for_the_peers_nobody_has_read_yet() -> Result<(), Failure> {
    let fleet = Fleet::new(&calling(joined().place([at("shop", "web"), at("api", "box")])))?;
    let (placement, both, on) = (fleet.placed()?, fleet.unaddressed(), literal!(Id<Machine>, "web"));
    let mut first = both.clone();
    first.evidence.machines.retain(|machine, _| *machine == on);
    let refused = [&both, &first].map(|fleet| placement.admit(Some(&on), &fleet.evidence).is_err());
    assert_eq!(refused, [true, false]);
    Ok(())
}

#[test]
fn a_public_address_needs_no_path() -> Result<(), Failure> {
    let placement = Fleet::new(&reading(production(["box", "web"]), |api| api.select("web").public_url()))?.placed()?;
    assert_eq!((copies(&placement, "shop"), placement.refused), (on(&[("web", 1)]), BTreeMap::new()));
    Ok(())
}

#[rstest]
#[case::in_two_places(
    |fleet: Fleet| fleet.running(files(), on(&[("box", 1), ("web", 1)])),
    MachineConflict::Unsuitable { workload: files(), reason: UnsuitableReason::Ambiguous(["box", "web"].map(|machine| literal!(Id<Machine>, machine)).into()) }.on(&literal!(Name, "box"))
)]
#[case::on_another_machine(
    |fleet: Fleet| fleet.running(files(), on(&[("box", 1)])).storing(files(), &["box"]),
    MachineConflict::Unreachable { workload: web("shop"), destination: files(), is_running: true }.on(&literal!(Name, "web"))
)]
fn admission_refuses_a_program_whose_volume_is(#[case] observed: fn(Fleet) -> Fleet, #[case] want: PlacementConflict) -> Result<(), Failure> {
    let apps = ["shop", "blog"].map(|name| program(name, Process::new().mounts("/uploads", volume("files"))));
    let fleet = Fleet::new(&studio(production(["box", "web"]).volumes(volume("files"))).apps(apps))?.running(files(), on(&[("web", 1)]));
    let placement = fleet.applied("app:shop".parse()?)?;
    let conflicts = observed(fleet).admission(&placement);
    assert_eq!(conflicts.first(), Some(&want), "{conflicts:?}");
    Ok(())
}

#[rstest]
#[case::an_entrance_in_service(|fleet: Fleet| fleet.each(|limits| limits.availability = Availability::Unreachable), |workload: Address| {
    MachineConflict::Unreachable { workload, destination: (&literal!(Id<Machine>, "web")).into(), is_running: true }.on(&literal!(Name, "web"))
})]
#[case::a_running_program(|fleet: Fleet| fleet.known(web("shop"), |known| known.running = None), |workload: Address| PlacementConflict::Count { workload, copies: 1, assigned: 0 })]
fn a_route_alone_needs(#[case] observed: fn(Fleet) -> Fleet, #[case] want: fn(Address) -> PlacementConflict) -> Result<(), Failure> {
    let shop = program("shop", Process::new().port(3_000));
    let closed = Fleet::new(&studio(production(["web"])).apps(&shop))?;
    let running = closed.placed()?;
    let opened = production(["web"]).zone(cloudflare::zone("example.com")).ingress(ingress(server("web"))).routes(route(&shop));
    let open = Fleet { evidence: closed.deployed(&running).evidence, ..Fleet::new(&studio(opened).apps(shop))? };
    let (chosen, want) = ("route:example.com".parse::<Address>()?, vec![want(web("shop"))]);
    let published = open.applied(chosen.clone())?;
    let now = observed(open);
    assert_eq!([refusals(now.applied(chosen))?, now.admission(&published)], [want.clone(), want]);
    Ok(())
}

// --- [PROXIES]

#[rstest]
#[case::a_caller_that_has_to_run_there(calling(joined().place([at("shop", "web"), at("api", "box")])), Fleet::placed, &["web"], &["app:api/process:web"])]
#[case::a_caller_beside_what_it_calls(calling(joined().place([at("shop", "web"), at("api", "web")])), Fleet::placed, &["web"], &["app:api/process:web"])]
#[case::a_caller_that_may_run_there(calling(joined().place(at("api", "box"))), Fleet::placed, &["box", "web"], &["app:api/process:web"])]
#[case::a_caller_on_a_new_member_before_its_first_copy(
    calling(joined().place(at("api", "box")).machine_pools(
        machine_pool("burst", droplet("s-2vcpu-4gb").region("fra1").launch(Launch::new("ubuntu-24-04-x64")), 3).connection(MachineConnection::new().user("deploy"))
    )),
    |fleet: &Fleet| fleet.clone().with("burst-1", |limits| limits.availability = Availability::Active).placed(), &["box", "burst-1", "web"], &["app:api/process:web"]
)]
#[case::no_caller_while_it_is_the_only_machine(calling(production(["web"])), Fleet::placed, &[], &[])]
#[case::buckets_alone_beside_the_caller_of_a_program_that_is_not_deployed(
    calling(joined().place(place(ResourceKind::Bucket).on(server("web")))).apps(app("blog", node("blog")).resources("files", bucket(Unnamed))),
    |fleet: &Fleet| fleet.clone().running(web("shop"), on(&[("web", 1)])).applied(Address::from(&literal!(Id<App>, "blog"))), &["web"], &[]
)]
#[case::a_server_of_buckets(
    studio(joined().place(place(ResourceKind::Bucket).on(server("box")))).apps(app("shop", node("shop")).resources("files", bucket(Unnamed))), Fleet::placed, &["box"], &[]
)]
fn a_machine_gets_a_proxy_for(#[case] declared: Backend, #[case] applied: fn(&Fleet) -> Result<Placement, PlanError>, #[case] machines: &[&str], #[case] called: &[&str]) -> Result<(), Failure> {
    let placement = applied(&Fleet::new(&declared)?)?;
    let proxies = placement.allocations.iter().filter(|held| held.workload == proxy(&held.machine)).map(|held| &held.machine);
    let fronted = proxies.map(|machine| (machine.name().to_string(), placement.fronted(machine).into_iter().map(ToString::to_string).collect_vec())).collect_vec();
    assert_eq!(fronted, machines.iter().map(|machine| ((*machine).to_owned(), called.iter().map(ToString::to_string).collect_vec())).collect_vec());
    Ok(())
}

#[rstest]
#[case::wherever_a_caller_may_run(None, &["app:shop"])]
#[case::unless_its_rule_leaves_the_machine_out(Some(at("shop", "web")), &[])]
fn a_proxy_needs_its_room(#[case] rule: Option<Place>, #[case] want: &[&str]) -> Result<(), Failure> {
    let blog = program("blog", Process::new().memory("256MiB"));
    let fleet = Fleet::new(&calling(joined().place([at("api", "web"), at("blog", "box")]).place(rule)).apps(blog))?;
    let placement = fleet.with("box", |limits| limits.memory_bytes = Some(256 << 20)).placed()?;
    let proxy = proxy(&literal!(Id<Machine>, "box"));
    let is_short = |conflict: &PlacementConflict| matches!(of_machine(conflict), Some(MachineConflict::Capacity { resource: Resource::Memory, needed, .. }) if needed.get(&proxy) == Some(&(64 << 20)));
    let refused = placement.refused.iter().map(|(app, conflicts)| (app.to_string(), conflicts.iter().any(is_short))).collect_vec();
    assert_eq!(refused, want.iter().map(|app| ((*app).to_owned(), true)).collect_vec());
    Ok(())
}

#[test]
fn a_proxy_that_needs_no_processor_stands_beside_too_many_runs_of_a_task() -> Result<(), Failure> {
    let export = program("export", Process::new().cpus(3).run(ProcessRun::manual()));
    let fleet = Fleet::new(&calling(joined().place([at("api", "web"), at("export", "web")])).apps(export))?.running(web("export"), on(&[("box", 2)]));
    let placement = fleet.placed()?;
    assert_eq!((copies(&placement, "shop"), &placement.refused), (on(&[("web", 1)]), &BTreeMap::new()), "no copy starts beside the runs");
    let proxies = placement.allocations.iter().filter(|held| held.workload == proxy(&held.machine)).map(|held| held.machine.name().to_string());
    assert_eq!(proxies.collect_vec(), ["box", "web"]);
    Ok(())
}

#[test]
fn a_caller_gets_a_place_while_what_it_calls_runs_on_every_machine() -> Result<(), Failure> {
    let rule = place(program("api", Process::new())).replicas(Replicas::each());
    let fleet = Fleet::new(&calling(joined().place(rule)))?.running(web("api"), on(&[("box", 1), ("web", 1)]));
    let placement = fleet.applied("app:shop".parse()?)?;
    assert_eq!(copies(&placement, "shop").copies(), 1, "no machine is nearer to it than another: {}", placement.selection);
    Ok(())
}
