use std::{collections::BTreeSet, io};

use itertools::Itertools;
use rstest::rstest;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_costs::quotas::{QuotaDemand, Slots};
use zirbana_declarations::digitalocean::{Launch, droplet};
use zirbana_declarations::{Cluster, Environment, MachineConnection, MachinePool, Place, Process, Rate, RatePeriod, Replicas, ResourceKind, Standbys, VolumeAccess};
use zirbana_declarations::{app, aws, cluster, instance, k3s, machine_pool, node, place, postgres, queue, receive, shared_filesystem, subnet, volume, vpc};
use zirbana_placement::PlacementConflict;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{Availability, FailureDomain, Resource};
use zirbana_placement::scheduling::Unmet;

use crate::{Failure, Fleet, copies, hourly, in_cluster, office, on, production, program, range, refusals, server, studio, waking, web};

// --- [FIXTURES] ------------------------------------------------------------------------

fn pool(name: &str) -> MachinePool { machine_pool(name, droplet("s-2vcpu-4gb").region("fra1").launch(Launch::new("ubuntu-24-04-x64")), 3).connection(MachineConnection::new().user("deploy")) }

fn spending(amount: u32, per: RatePeriod) -> MachinePool { pool("burst").spend(Rate::new(amount, "EUR", per)) }

fn priced(fleet: Fleet) -> Fleet { fleet.each(|limits| limits.cost = hourly(3, "EUR").map(|cost| cost.capped(2_000.into()))) }

fn reserving(fleet: Fleet, available: u64) -> Fleet {
    let members = [1, 2, 3].map(|number| Address::from(&literal!(Id<Machine>, &format!("burst-{number}"))));
    let slots = vec![Slots { orders: BTreeSet::from(members.clone()), available, units: 2 }];
    fleet.within(QuotaDemand { scope: "fra1".to_owned(), name: "vcpus".to_owned(), remaining: 2, is_steady: true, required: members.map(|member| (member, 2)).into(), slots })
}

fn installed() -> Cluster { cluster("main", k3s("v1.37.4+k3s1", server("box"))) }

fn bursting(pool: MachinePool) -> Environment { production(["web"]).machine_pools(pool) }

fn being(fleet: Fleet, machine: &str, availability: Availability) -> Fleet { fleet.with(machine, |limits| limits.availability = availability) }

fn leaving(fleet: Fleet, availability: Availability) -> Fleet { being(fleet, "box", availability).running(web("mail"), on(&[("box", 1)])) }

fn zoned(fleet: Fleet) -> Fleet {
    let members = [("burst", "graz"), ("peak", "vienna")].into_iter().cartesian_product(1..=3);
    members.fold(fleet.each(|limits| limits.cpus = Some(2)), |fleet, ((pool, site), number)| {
        fleet.with(&format!("{pool}-{number}"), |limits| limits.failure_domain = Some(FailureDomain::Site(literal!(Name, site))))
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RANGES]

#[rstest]
#[case::the_cpus_of_its_machines(
    production(["box", "web"]), |fleet: Fleet| fleet, &[("box", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Capacity { resource: Resource::Cpu, .. })
)]
#[case::the_most_members_of_its_pool(
    bursting(pool("burst")), |fleet: Fleet| fleet, &[("burst-1", 2), ("burst-2", 2), ("burst-3", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Members { members: 3, .. })
)]
#[case::what_its_pool_may_cost_in_an_hour(
    bursting(spending(6, RatePeriod::Hour)), priced, &[("burst-1", 2), ("burst-2", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Spend { members: 2, .. })
)]
#[case::what_its_pool_may_cost_in_a_month_at_the_cap_of_each_member(
    bursting(spending(4_000, RatePeriod::Month)), priced, &[("burst-1", 2), ("burst-2", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Spend { members: 2, .. })
)]
#[case::what_its_pool_may_cost_beside_a_member_that_takes_no_copy(
    bursting(spending(6, RatePeriod::Hour)), |fleet: Fleet| being(priced(fleet), "burst-2", Availability::Cordoned), &[("burst-1", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Spend { members: 2, .. })
)]
#[case::a_price_that_nobody_knows(
    bursting(spending(6, RatePeriod::Hour)), |fleet: Fleet| fleet, &[("web", 2)], |limit: &PlacementConflict| matches!(limit, PlacementConflict::Unpriced { .. })
)]
#[case::the_quota_of_its_account(
    bursting(pool("burst")), |fleet: Fleet| reserving(fleet, 0), &[("burst-1", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Quota { required: 4, remaining: 2, .. })
)]
#[case::the_quota_beside_an_instance_that_is_reserved(
    bursting(pool("burst")), |fleet: Fleet| reserving(fleet, 1), &[("burst-1", 2), ("burst-2", 2), ("web", 2)],
    |limit: &PlacementConflict| matches!(limit, PlacementConflict::Quota { .. })
)]
fn a_range_ends_at(#[case] production: Environment, #[case] observed: fn(Fleet) -> Fleet, #[case] want: &[(&str, usize)], #[case] is_told: fn(&PlacementConflict) -> bool) -> Result<(), Failure> {
    let mail = program("mail", Process::new().cpus(2));
    let fleet = Fleet::new(&studio(production.place(place(&mail).replicas(range()))).apps(mail))?.desiring(web("mail"), 20);
    let placement = observed(fleet).placed()?;
    let unmet = placement.unmet.get(&web("mail")).ok_or(Failure::Missing("shortage"))?;
    assert_eq!((copies(&placement, "mail"), unmet.desired, unmet.placed), (on(want), 20, on(want).copies()));
    let (full, named) = (want.iter().map(|(machine, _)| literal!(Name, machine)), unmet.limits.iter().filter_map(PlacementConflict::machine).cloned());
    assert_eq!(&full.collect::<BTreeSet<_>>() - &named.collect::<BTreeSet<_>>(), BTreeSet::new(), "machines that do not say why they take no more: {unmet}");
    assert!(unmet.limits.iter().any(is_told), "{unmet}");
    let recorded = serde_json::to_vec(unmet).map_err(io::Error::from)?;
    assert_eq!(zirbana::decoding::read::<Unmet>(&recorded).map_err(io::Error::other)?, *unmet);
    Ok(())
}

#[rstest]
#[case::the_smallest_part_of_its_range_first(
    Vec::new(), [range().into(), range().into()], [1, 2], |fleet: Fleet| fleet.desiring(web("mail"), 4).desiring(web("shop"), 2), [&[("web", 2)][..], &[("web", 1)]]
)]
#[case::no_member_that_the_demand_of_another_opened(
    vec![pool("burst")], [2.into(), range().into()], [1, 2],
    |fleet: Fleet| {
        let fleet = fleet.desiring(web("shop"), 2).running(web("mail"), on(&[("web", 2)])).running(web("shop"), on(&[("web", 1)]));
        being(fleet, "burst-1", Availability::Active)
    },
    [&[("web", 2)][..], &[("burst-1", 1), ("web", 1)]]
)]
#[case::the_room_that_a_peak_leaves(
    vec![pool("burst")], [2.into(), range().into()], [1, 2],
    |fleet: Fleet| {
        let fleet = fleet.desiring(web("shop"), 1).running(web("mail"), on(&[("burst-1", 1), ("web", 1)])).running(web("shop"), on(&[("web", 1)]));
        being(fleet, "burst-1", Availability::Active)
    },
    [&[("web", 2)][..], &[("web", 1)]]
)]
#[case::the_later_member_that_somebody_reviewed(
    vec![pool("burst")], [range().into(), range().into()], [2, 2], |fleet: Fleet| fleet.desiring(web("shop"), 2).assigned(web("mail"), on(&[("burst-2", 2), ("web", 1)])),
    [&[("burst-2", 2), ("web", 1)][..], &[("burst-1", 1), ("web", 1)]]
)]
fn beside_another_app_copies_take(
    #[case] pools: Vec<MachinePool>,
    #[case] replicas: [Replicas; 2],
    #[case] cpus: [u32; 2],
    #[case] observed: fn(Fleet) -> Fleet,
    #[case] want: [&[(&str, usize)]; 2],
) -> Result<(), Failure> {
    let [mail, shop] = cpus.map(|cpus| Process::new().cpus(cpus));
    let (mail, shop, [ours, theirs]) = (program("mail", mail), program("shop", shop), replicas);
    let rules = [place(&mail).replicas(ours), place(&shop).replicas(theirs)];
    let placement = observed(Fleet::new(&studio(production(["web"]).machine_pools(pools).place(rules)).apps([mail, shop]))?).placed()?;
    assert_eq!(["mail", "shop"].map(|app| copies(&placement, app)), want.map(on));
    Ok(())
}

#[rstest]
#[case::on_every_machine_it_may_use(
    production(["box", "web"]).machine_pools(pool("burst")), Process::new().cpus(4), None, on(&["box", "burst-1", "burst-2", "burst-3", "web"].map(|machine| (machine, 0)))
)]
#[case::beside_its_volume(production(["box", "web"]).volumes(volume("mail")), Process::new().mounts("/data", volume("mail")), None, on(&[("web", 0)]))]
#[case::in_its_cluster(production(["box", "web"]).clusters(installed()), Process::new().cpus(4), Some(installed()), in_cluster(0))]
fn a_sleeping_process_reserves_nothing_and_can_wake(#[case] production: Environment, #[case] process: Process, #[case] target: Option<Cluster>, #[case] want: Assignment) -> Result<(), Failure> {
    let (mail, shop) = (app("mail", node("mail")).resources("mail", receive(queue("mail"))).processes("web", process), program("shop", Process::new().cpus(4)));
    let waking = target.into_iter().fold(place(&mail).replicas(waking()), Place::on);
    let production = production.networks(office(["box", "web"])).place([waking, place(&shop).on(server("web"))]);
    let placement = Fleet::new(&studio(production).apps([mail, shop]))?.storing("volume:mail".parse()?, &["web"]).placed()?;
    assert_eq!((placement.on(&web("mail")), copies(&placement, "shop"), placement.unmet.len()), (want, on(&[("web", 1)]), 0));
    Ok(())
}

// --- [POOLS]

#[rstest]
#[case::with_no_member_while_the_others_have_room(bursting(pool("burst")), range(), |fleet: Fleet| fleet.desiring(web("mail"), 2), &[("web", 2)])]
#[case::with_the_first_members_once_the_others_are_full(bursting(pool("burst")), range(), |fleet: Fleet| fleet.desiring(web("mail"), 4), &[("burst-1", 2), ("web", 2)])]
#[case::with_a_leaving_member_before_another(
    bursting(pool("burst")), range(), |fleet: Fleet| being(fleet, "burst-3", Availability::Retiring).desiring(web("mail"), 4), &[("burst-3", 2), ("web", 2)]
)]
#[case::with_the_members_a_pool_keeps_whatever_their_number(
    bursting(pool("burst").min(1)), range(), |fleet: Fleet| being(fleet, "burst-2", Availability::Active).desiring(web("mail"), 4), &[("burst-2", 2), ("web", 2)]
)]
#[case::on_members_in_different_zones(bursting(pool("burst")).machine_pools(pool("peak")), 3, zoned, &[("burst-1", 1), ("peak-1", 1), ("web", 1)])]
#[case::on_a_cordoned_machine_where_every_place_is_needed(
    production(["box", "web"]), range(), |fleet: Fleet| leaving(fleet, Availability::Cordoned).desiring(web("mail"), 4), &[("box", 1), ("web", 2)]
)]
#[case::on_each_reviewed_machine_but_a_lost_one(
    production(["box", "web"]), Replicas::each(), |fleet: Fleet| leaving(fleet, Availability::Lost).assigned(web("mail"), on(&[("box", 1), ("web", 1)])), &[("web", 1)]
)]
#[case::on_each_machine_but_a_drained_one(production(["box", "web"]), Replicas::each(), |fleet: Fleet| fleet.assigned(web("mail"), on(&[("web", 1)])), &[("web", 1)])]
fn copies_stand(#[case] production: Environment, #[case] replicas: impl Into<Replicas>, #[case] observed: fn(Fleet) -> Fleet, #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let mail = program("mail", Process::new().cpus(2));
    let fleet = Fleet::new(&studio(production.place(place(&mail).replicas(replicas))).apps(mail))?;
    assert_eq!(copies(&observed(fleet).placed()?, "mail"), on(want));
    Ok(())
}

#[test]
fn an_app_is_applied_alone_beside_another_on_a_shared_volume_of_several_machines() -> Result<(), Failure> {
    let media = shared_filesystem("media", aws::efs("eu-central-1").subnets("subnet-1"));
    let files = volume("files").storage(&media).access(VolumeAccess::shared());
    let apps = ["blog", "shop"].map(|name| program(name, Process::new().mounts("/media", &files)));
    let fleet = Fleet::new(&studio(production(["box", "web"]).networks(office(["box", "web"])).shared_filesystems(media).volumes(files)).apps(apps))?;
    let placement = fleet.placed()?;
    assert_eq!(refusals(fleet.deployed(&placement).applied("app:shop".parse()?))?, []);
    Ok(())
}

#[rstest]
#[case::in_service(Availability::Active, &[("burst-1", 1), ("web", 1)])]
#[case::cordoned(Availability::Cordoned, &[("web", 2)])]
fn the_least_of_a_pool_is_the_member_in_use_whichever_app_is_applied(#[case] used: Availability, #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let apps = ["mail", "video"].map(|name| program(name, Process::new().cpus(1)));
    let rule = place(program("mail", Process::new())).replicas(2);
    let fleet = Fleet::new(&studio(production(["web"]).machine_pools(pool("burst").min(1)).place(rule)).apps(apps))?.with("burst-1", |limits| limits.availability = used);
    let fleet = fleet.with("burst-2", |limits| limits.availability = Availability::Active).running(web("mail"), on(&[("web", 2)])).running(web("video"), on(&[("burst-1", 1)]));
    assert_eq!(copies(&fleet.applied("app:mail".parse()?)?, "mail"), on(want));
    Ok(())
}

#[rstest]
#[case::beside_a_member_nobody_ordered("burst-1", Availability::Unordered, &["box", "web"])]
#[case::on_a_new_member_before_its_first_copy("burst-1", Availability::Active, &["box", "burst-1", "web"])]
#[case::on_a_cordoned_machine("box", Availability::Cordoned, &["box", "web"])]
#[case::beside_a_machine_that_gives_no_answer("box", Availability::Unreachable, &["web"])]
fn a_shared_volume_stands_wherever_a_range_may_start_a_copy_and_reaches_its_files(#[case] machine: &str, #[case] state: Availability, #[case] want: &[&str]) -> Result<(), Failure> {
    let media = shared_filesystem("media", aws::efs("eu-central-1").subnets("subnet-1"));
    let files = volume("files").storage(&media).access(VolumeAccess::shared());
    let shop = program("shop", Process::new().cpus(0.1).mounts("/media", &files));
    let joined = vpc("office", "10.30.0.0/16").subnets(subnet("10.30.1.0/24").machines((server("web"), server("box"), pool("burst"))));
    let production = production(["box", "far", "web"]).networks(joined).machine_pools(pool("burst")).shared_filesystems(media).volumes(files).place(place(&shop).replicas(range()));
    let placement = Fleet::new(&studio(production).apps(shop))?.with(machine, |limits| limits.availability = state).placed()?;
    assert_eq!(placement.on(&"volume:files".parse()?), on(&want.iter().map(|name| (*name, 1)).collect_vec()));
    Ok(())
}

#[rstest]
#[case::before_any_has_data(1, &[], &["box", "yard"])]
#[case::where_each_has_data(1, &["box", "web"], &["box", "web"])]
#[case::before_the_last_one_has_data(2, &["box", "web"], &["box", "web", "yard"])]
#[case::before_any_other_has_data(2, &["web"], &["box", "web", "yard"])]
fn servers_with_standbys_stand_apart_and_keep_the_one_on_a_lost_machine(#[case] standbys: u32, #[case] stored: &[&str], #[case] want: &[&str]) -> Result<(), Failure> {
    let machines = ["box", "web", "yard"];
    let main = instance(ResourceKind::Postgres, "main").standbys(Standbys::new(standbys));
    let shop = app("shop", node("shop")).resources("db", postgres());
    let fleet = Fleet::new(&studio(production(machines).networks(office(machines)).instances(main)).apps(shop))?.with("web", |limits| limits.availability = Availability::Lost);
    let placement = fleet.storing("instance:main".parse()?, stored).placed()?;
    assert_eq!(placement.on(&"instance:main".parse()?), on(&want.iter().map(|name| (*name, 1)).collect_vec()), "{:?}", placement.refused);
    Ok(())
}

// --- [RELEASES]

#[rstest]
#[case::two_beside_two(Process::new().cpus(1), |fleet: Fleet| fleet, 2, Some(&[("web", 2)][..]))]
#[case::none_where_the_old_ones_fill_the_machine(Process::new().cpus(2), |fleet: Fleet| fleet, 2, None)]
#[case::one_less_beside_the_copy_that_holds_the_port(Process::new().cpus(1).port(3_000), |fleet: Fleet| fleet, 2, Some(&[("web", 1)][..]))]
#[case::where_the_copies_belong_since_a_peak(
    Process::new().cpus(1),
    |fleet: Fleet| {
        let fleet = fleet.with("burst-1", |limits| limits.availability = Availability::Active).running(web("shop"), on(&[("burst-1", 1), ("web", 2)]));
        fleet.assigned(web("shop"), on(&[("burst-1", 2), ("web", 2)]))
    },
    4, Some(&[("burst-1", 2), ("web", 2)][..])
)]
fn a_release_starts_as_many_copies_as_fit_beside_the_present_ones(
    #[case] process: Process,
    #[case] observed: fn(Fleet) -> Fleet,
    #[case] most: usize,
    #[case] want: Option<&[(&str, usize)]>,
) -> Result<(), Failure> {
    let shop = program("shop", process);
    let fleet = Fleet::new(&studio(production(["web"]).machine_pools(pool("burst")).place(place(&shop).replicas(2).on((server("web"), pool("burst"))))).apps(shop))?;
    let placement = fleet.placed()?;
    let present = observed(fleet.deployed(&placement));
    assert_eq!(placement.surge(&web("shop"), most, Some(&present.evidence))?, want.map(on));
    Ok(())
}
