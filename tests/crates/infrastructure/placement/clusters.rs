use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rstest::rstest;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_declarations::{Cluster, Place, PlaceOnItem, Process, ProcessRun, ResourceKind, Volume};
use zirbana_declarations::{app, aws, cluster, instance, k3s, kubernetes, node, place, postgres, queue, receive, volume};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{Availability, Resource};
use zirbana_placement::scheduling::Unmet;
use zirbana_placement::{Location, PlacementConflict, UnsuitableReason};

use crate::{Failure, Fleet, copies, in_cluster, office, on, production, program, range, refusals, server, studio, waking, web};

// --- [FIXTURES] ------------------------------------------------------------------------

fn outside() -> Cluster { cluster("main", kubernetes()) }

fn installed<const COUNT: usize>(members: [&str; COUNT]) -> Cluster { cluster("main", k3s("v1.37.4+k3s1", members.map(server))) }

fn files() -> Volume { volume("files").size("1 GiB") }

fn stored() -> Address { Address::from(&literal!(Id<Volume>, "files")) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PLACES]

#[rstest]
#[case::whose_volume_has_a_rule_of_its_own(vec![place(files()).on(outside())], None, PlacementConflict::Apart {
    workload: web("notes"), on: Location::Machine, volume: stored(), held: Location::Cluster(literal!(Id<Cluster>, "main"))
})]
#[case::that_enters_a_cluster_alone(vec![place(files()).on(server("web")), place(program("notes", Process::new())).on(outside())], None, PlacementConflict::Apart {
    workload: web("notes"), on: Location::Cluster(literal!(Id<Cluster>, "main")), volume: stored(), held: Location::Machine
})]
#[case::that_shares_it_with_one_in_a_cluster(vec![place(program("notes", Process::new())).on(outside())], None, PlacementConflict::Apart {
    workload: web("mail"), on: Location::Machine, volume: stored(), held: Location::Cluster(literal!(Id<Cluster>, "main"))
})]
#[case::whose_files_are_in_a_cluster_that_no_rule_names(Vec::new(), Some(in_cluster(1)), PlacementConflict::Stored {
    workload: stored(), at: Address::from(&literal!(Id<Cluster>, "main")), to: Location::Machine
})]
fn a_program_stays_with_its_volume(#[case] rules: Vec<Place>, #[case] recorded: Option<Assignment>, #[case] want: PlacementConflict) -> Result<(), Failure> {
    let apps = ["notes", "mail"].map(|name| program(name, Process::new().mounts("/data", files())));
    let fleet = Fleet::new(&studio(production(["web"]).clusters(outside()).volumes(files()).place(rules)).apps(apps))?;
    let fleet = recorded.into_iter().fold(fleet, |fleet, recorded| fleet.running(stored(), recorded));
    let refused = refusals(fleet.placed())?;
    assert!(refused.contains(&want), "{refused:?}");
    Ok(())
}

#[test]
fn a_volume_follows_its_app_into_a_cluster_and_stands_in_one_place() -> Result<(), Failure> {
    let members = ["box", "far", "web"];
    let notes = program("notes", Process::new().mounts("/data", files()));
    let production = production(members).networks(office(members)).clusters(installed(members)).volumes(files()).place(place(&notes).on(installed(members)));
    let fleet = Fleet::new(&studio(production).apps(notes))?;
    let placement = fleet.placed()?;
    let again = fleet.deployed(&placement).applied("app:notes".parse()?)?;
    assert_eq!((&again.refused, copies(&again, "notes"), again.on(&stored())), (&BTreeMap::new(), in_cluster(1), in_cluster(1)));
    Ok(())
}

#[test]
fn an_app_moves_into_a_cluster_and_back_only_when_it_is_applied_itself() -> Result<(), Failure> {
    let shop = app("shop", node("shop")).processes("web", Process::new().port(3_000)).processes("work", Process::new()).processes("migrate", Process::new().run(ProcessRun::release()));
    let declared = |rule: Option<Place>| Fleet::new(&studio(production(["web"]).clusters(outside()).place(rule)).apps((&shop, program("blog", Process::new()))));
    let (here, there) = (declared(None)?, declared(Some(place(&shop).on(outside())))?);
    let [shop, blog] = ["app:shop", "app:blog"].try_map(str::parse::<Address>)?;
    let (on_machines, on_web) = (here.placed()?, on(&[("web", 3)]));
    let in_cluster_now = there.clone().deployed(&on_machines).applied(shop.clone())?;
    let back = here.deployed(&in_cluster_now);
    let places = [&on_machines, &in_cluster_now, &there.deployed(&on_machines).applied(blog.clone())?, &back.applied(blog)?, &back.applied(shop.clone())?];
    let places = places.map(|placement| Assignment(placement.on(&shop).occupied()));
    assert_eq!(places, [on_web.clone(), in_cluster(3), on_web.clone(), in_cluster(3), on_web], "a rule moves an app when the app itself is applied");
    Ok(())
}

#[test]
fn an_app_in_a_cluster_sends_its_messages_without_a_relay_on_the_members() -> Result<(), Failure> {
    let supplied = instance(ResourceKind::Postgres, "primary").hosted(aws::rds("eu-west-1", "db.t4g.medium"));
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("mail", queue("mail"));
    let blog = app("blog", node("blog")).resources("mail", receive(queue("mail")));
    let rules = [place(&shop).on(installed(["far"])), place(ResourceKind::Postgres).on(server("box"))];
    let production = production(["box", "far"]).clusters(installed(["far"])).instances(supplied.serves(&shop)).place(rules);
    let placement = Fleet::new(&studio(production).apps((shop, blog)))?.applied("app:shop".parse()?)?;
    let relays = [("app:blog/queue:mail".parse()?, BTreeSet::from([literal!(Id<Machine>, "box")])), ("app:shop/database:db".parse()?, BTreeSet::new())];
    assert_eq!(placement.relays, BTreeMap::from(relays));
    Ok(())
}

// --- [RANGES]

#[rstest]
#[case::on_a_machine(server("web").into())]
#[case::in_a_cluster(installed(["web"]).into())]
fn a_range_from_zero_that_reaches_nothing_gets_no_copy_and_says_why(#[case] place_of: PlaceOnItem) -> Result<(), Failure> {
    let mail = app("mail", node("mail")).resources("mail", receive(queue("mail")));
    let main = instance(ResourceKind::Postgres, "main");
    let rules = [place(&mail).replicas(waking()).on(place_of), place(&main).on(server("box"))];
    let fleet = Fleet::new(&studio(production(["box", "web"]).clusters(installed(["web"])).instances(main).place(rules)).apps(mail))?;
    let placement = fleet.desiring(web("mail"), 3).placed()?;
    let unreached = PlacementConflict::Unreachable { workload: web("mail"), machine: literal!(Name, "web"), destination: "instance:main".parse()?, is_running: true };
    assert_eq!((placement.refused, placement.unmet), (BTreeMap::new(), BTreeMap::from([(web("mail"), Unmet { desired: 3, placed: 0, limits: vec![unreached] })])));
    Ok(())
}

#[rstest]
#[case::that_start_with_it(None)]
#[case::that_run_in_a_cluster(Some(in_cluster(4)))]
#[case::that_run_on_a_machine(Some(on(&[("web", 4)])))]
fn a_range_leaves_the_connections_of_its_database_to_the_copies(#[case] running: Option<Assignment>) -> Result<(), Failure> {
    let db = postgres();
    let mail = app("mail", node("mail")).resources("db", &db).processes("web", Process::new()).processes("work", Process::new().cpus(0.1));
    let (work, database) = (mail.select("work").address().parse::<Address>()?, mail.select(&db).address()?.parse::<Address>()?);
    let rules = [place(mail.select("web")).on(outside()).replicas(4), place(mail.select("work")).replicas(range())];
    let fleet = Fleet::new(&studio(production(["web"]).clusters(outside()).place(rules)).apps(mail))?.connecting(database.clone(), 6).desiring(work.clone(), 5);
    let placement = match running {
        None => fleet.placed(),
        Some(running) => fleet.running(web("mail"), running).applied(work.clone()),
    }?;
    let limits = vec![PlacementConflict::Connections { database, copies: 7, most: 6 }];
    assert_eq!((placement.on(&work), placement.unmet), (on(&[("web", 2)]), BTreeMap::from([(work, Unmet { desired: 5, placed: 2, limits })])));
    Ok(())
}

// --- [MEMBERS]

#[rstest]
#[case::a_range_at_its_fewest(|fleet: Fleet| fleet.desiring(web("mail"), 1), [(1_000, 640), (1_500, 896)])]
#[case::a_range_at_its_peak(|fleet: Fleet| fleet.desiring(web("mail"), 7), [(1_000, 640), (1_500, 896)])]
#[case::a_proxy_that_nothing_needs_any_more(
    |fleet: Fleet| {
        let proxy = Address::from(&literal!(Id<Instance>, "reverse-proxy-box"));
        fleet.running(proxy.clone(), on(&[("box", 1)])).limited(proxy, "box", 128)
    },
    [(1_000, 768), (1_500, 896)]
)]
fn the_scheduler_of_a_cluster_holds_back_the_most_that_runs_beside_its_pods(#[case] observed: fn(Fleet) -> Fleet, #[case] want: [(u32, u64); 2]) -> Result<(), Failure> {
    let (api, mail) = (program("api", Process::new().cpus(0.5).memory("256MiB")), program("mail", Process::new().cpus(0.1).memory("64MiB")));
    let rules = [place(&api).on(server("web")), place(&mail).replicas(range())];
    let reserved = observed(Fleet::new(&studio(production(["box", "web"]).place(rules)).apps([api, mail]))?).placed()?.reserved;
    let amounts = reserved.into_values().map(|held| Some((held.compute.cpus?.thousandths().get(), held.compute.memory?.0.get() >> 20)));
    assert_eq!(amounts.collect_vec(), want.map(Some));
    Ok(())
}

#[rstest]
#[case::nobody_knows(0, None, &[Resource::Cpu, Resource::Memory])]
#[case::another_machine_shows(64, Some(640), &[Resource::Cpu])]
fn a_range_without_stated_amounts_counts_as_on_another_machine_or_is_named(#[case] seen: u64, #[case] held: Option<u64>, #[case] unstated: &[Resource]) -> Result<(), Failure> {
    let mail = app("mail", node("mail")).resources("mail", receive(queue("mail")));
    let rules = [place(&mail).replicas(waking()), place(ResourceKind::Postgres).on(server("web"))];
    let fleet = Fleet::new(&studio(production(["box", "web"]).place(rules)).apps(mail))?.limited(web("mail"), "web", seen);
    let reserved = fleet.placed()?.reserved.remove(&literal!(Id<Machine>, "box")).ok_or(Failure::Missing("reservation"))?;
    assert_eq!(reserved.compute.memory.map(|memory| memory.0.get() >> 20), held);
    assert_eq!(reserved.unstated, unstated.iter().map(|&resource| (resource, BTreeSet::from([web("mail")]))).collect());
    Ok(())
}

#[test]
fn a_member_of_a_cluster_holds_what_its_scheduler_leaves_and_no_more() -> Result<(), Failure> {
    let main = instance(ResourceKind::Postgres, "main");
    let mail = app("mail", node("mail")).resources("db", postgres()).processes("web", Process::new().cpus(0.1));
    let rules = [place(&main).on(server("box")), place(&mail).on([server("box"), server("web")]).replicas(range())];
    let production = production(["box", "web"]).networks(office(["box", "web"])).clusters(installed(["box"])).instances(main).place(rules);
    let fleet = Fleet::new(&studio(production).apps(mail))?.desiring(web("mail"), 20).with("web", |limits| limits.availability = Availability::Cordoned);
    let placement = fleet.placed()?;
    assert_eq!(copies(&placement, "mail"), on(&[("box", 10)]));
    let is_shared = |limit: &PlacementConflict| matches!(limit, PlacementConflict::Unsuitable { machine, reason: UnsuitableReason::Shared { copies: 10 }, .. } if *machine == literal!(Name, "box"));
    assert!(placement.unmet.values().flat_map(|unmet| &unmet.limits).any(is_shared), "{:?}", placement.unmet);
    let main = "instance:main".parse::<Address>()?;
    let budgets = placement.memory.values().filter_map(|servers| servers.get(&main)).map(|budget| budget.0.get() >> 20);
    assert_eq!(budgets.collect_vec(), [512], "the rest belongs to the pods");
    Ok(())
}
