use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{nebts, nev};
use rstest::rstest;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::rates::{Period, Rate};
use zirbana_placement::candidates::{Assignment, Candidates};
use zirbana_placement::dependencies::{Link, Relation};
use zirbana_placement::inventory::{Availability, Compute, Evidence, FailureDomain, Limits, Quota, Reservation, Resource};
use zirbana_placement::placement::{self, Placement};
use zirbana_placement::scheduling::{Reserved, Unmet, proxy};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;
use zirbana_placement::{Interruption, PlacementConflict, PlanError};
use zirbana_placement_tests::{changed, deployed, observed, solved};
use zirbana_project_tests::decode;
use zirbana_reachability::networks::{Attachment, Host, Interface};

use crate::{DB, Failure, backend, target, web_app};

// --- [VALUES] --------------------------------------------------------------------------

const RANGE: &str = r#""replicas":{"autoscale":{"min":1,"max":20,"targets":[{"cpu":0.7}]}}"#;

const WAKING: &str = r#""replicas":{"autoscale":{"min":0,"max":20,"targets":[{"queueAge":"1m"}]}}"#;

const MAIL: &str = r#""mail":{"receive":{"queue":{"name":"mail"}}}"#;

const POOL: &str = r#""machinePools":[{"id":"machine-pool:burst","capacity":{"digitalocean.droplet":{"region":"fra1","size":"s-2vcpu-4gb","launch":{"image":"ubuntu-24-04-x64"}}},"max":3,
    "connection":{"user":"deploy"}SPEND}]"#;

const OFFICE: &str = r#""networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}]"#;

// --- [TYPES] ---------------------------------------------------------------------------

struct Fleet {
    document: Document,
    evidence: Evidence,
}

impl Fleet {
    fn new(machines: &[&str], apps: &[String], fields: &str) -> Result<Self, Failure> {
        let document = decode(&backend("", machines, apps, &format!(",{fields}")))?;
        let environment = target(&document)?;
        let evidence = observed(environment);
        let members = environment.machines.iter().filter(|machine| machine.pool.is_some()).map(|machine| machine.id.name().clone()).collect::<BTreeSet<_>>();
        let machines = evidence.machines.into_iter().map(|(name, limits)| {
            let availability = if members.contains(&name) { Availability::Unordered } else { Availability::Active };
            (name, Limits { availability, cpus: Some(4), ..limits })
        });
        Ok(Self { document, evidence: Evidence { machines: machines.collect(), ..evidence } })
    }

    fn desiring(mut self, desired: &[(&str, usize)]) -> Result<Self, Failure> {
        self.evidence.desired = desired.iter().map(|(app, copies)| Ok((process(app)?, *copies))).collect::<Result<_, Failure>>()?;
        Ok(self)
    }

    fn with(mut self, machine: &str, change: impl FnOnce(&mut Limits)) -> Result<Self, Failure> {
        change(self.evidence.machines.get_mut(&machine.parse::<Name>()?).ok_or(Failure::Missing("machine"))?);
        Ok(self)
    }

    fn running(mut self, app: &str, on: &[(&str, usize)]) -> Result<Self, Failure> {
        self.evidence.running.insert(process(app)?, on.iter().map(|(machine, copies)| Ok((machine.parse()?, *copies))).collect::<Result<_, Failure>>()?);
        Ok(self)
    }

    fn placement(&self) -> Result<Placement, Failure> { Ok(solved(&self.document, target(&self.document)?, self.evidence.clone())?) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn process(app: &str) -> Result<Address, Failure> { Ok(format!("app:{app}/process:web").parse()?) }

fn ranged(apps: &[&str]) -> String { apps.iter().map(|app| format!(r#"{{"workload":"app:{app}/process:web",{RANGE}}}"#)).collect::<Vec<_>>().join(",") }

fn hosts(placement: &Placement, app: &str) -> Result<BTreeMap<String, usize>, Failure> {
    let process = process(app)?;
    Ok(placement.allocations().filter(|held| *held.workload == process).map(|held| (held.machine.name().to_string(), held.copies)).collect())
}

fn surging(placement: &Placement, most: usize, evidence: &Evidence) -> Result<Option<BTreeMap<String, usize>>, Failure> {
    let beside = placement.surge(&process("shop")?, most, evidence)?;
    Ok(beside.map(|beside| beside.machines().map(|(machine, copies)| (machine.name().to_string(), copies.get())).collect()))
}

fn placed(fleet: &Fleet, app: &str) -> Result<Option<BTreeMap<String, usize>>, Failure> {
    match fleet.placement() {
        Err(Failure::Plan(PlanError::Conflicts(_))) => Ok(None),
        placement => hosts(&placement?, app).map(Some),
    }
}

fn counted(on: &[(&str, usize)]) -> BTreeMap<String, usize> { on.iter().map(|(machine, copies)| ((*machine).to_owned(), *copies)).collect() }

fn rate(hourly: i64) -> Result<Rate, Failure> { Rate::new(hourly.into(), "EUR".parse().map_err(|_| Failure::Missing("currency"))?, Period::Hour).map_err(|_| Failure::Missing("rate")) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RANGES]

#[test]
fn a_range_gets_the_copies_that_fit_and_names_what_is_in_the_way_of_the_rest() -> Result<(), Failure> {
    let place = format!(r#""place":[{}]"#, ranged(&["mail"]));
    let placement = Fleet::new(&["box", "web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &place)?.desiring(&[("mail", 7)])?.placement()?;
    assert_eq!(hosts(&placement, "mail")?, counted(&[("box", 2), ("web", 2)]));
    let unmet = placement.unmet.get(&process("mail")?).ok_or(Failure::Missing("shortage"))?;
    assert_eq!((unmet.desired, unmet.placed), (7, 4));
    let short = unmet.limits.iter().map(|limit| if let PlacementConflict::Capacity { machine, resource: Resource::Cpu, .. } = limit { Some(machine.to_string()) } else { None });
    assert_eq!(short.collect::<Vec<_>>(), [Some("box".to_owned()), Some("web".to_owned())], "{unmet}");
    Ok(())
}

#[test]
fn unmet_demand_reads_back_as_it_was_written() -> Result<(), Failure> {
    let (mail, pool) = (process("mail")?, "machine-pool:burst".parse::<Id<{ Kind::MachinePool }>>()?);
    let settings = Site::from(Subject::Backend).keys(&["postgres", "shared_buffers"]).index(0);
    let limits = vec![
        PlacementConflict::Capacity {
            machine: "web".parse()?,
            resource: Resource::Memory,
            needed: BTreeMap::from([(mail.clone(), 1 << 40)]),
            held: BTreeMap::new(),
            observed: Some(1 << 30),
            others: None,
        },
        PlacementConflict::Port { machine: "web".parse()?, port: NonZero::<u16>::MIN, claims: vec![Site::from(mail.clone()).key("port")] },
        PlacementConflict::Invalid(settings.refuse("a server takes no list")),
        PlacementConflict::Stranded(Link { from: mail.clone(), relation: Relation::RunsOn, to: "machine:web".parse()? }),
        PlacementConflict::Spend { pool, members: 2 },
        PlacementConflict::Joint(nev![mail]),
        PlacementConflict::Untried(Interruption::Time),
    ];
    let unmet = Unmet { desired: 7, placed: 4, limits };
    assert_eq!(zirbana::decoding::read::<Unmet>(&serde_json::to_vec(&unmet)?)?, unmet);
    Ok(())
}

#[test]
fn scarce_room_raises_the_smallest_part_before_the_number_of_copies() -> Result<(), Failure> {
    let apps = [web_app("mail", "", r#"{"cpus":1}"#), web_app("video", "", r#"{"cpus":2}"#)];
    let fleet = Fleet::new(&["web"], &apps, &format!(r#""place":[{}]"#, ranged(&["mail", "video"])))?.desiring(&[("mail", 4), ("video", 2)])?;
    let placement = fleet.placement()?;
    assert_eq!([hosts(&placement, "mail")?, hosts(&placement, "video")?], [counted(&[("web", 2)]), counted(&[("web", 1)])]);
    Ok(())
}

#[test]
fn a_sleeping_process_reserves_nothing_and_keeps_every_machine_it_may_wake_on() -> Result<(), Failure> {
    let apps = [web_app("mail", MAIL, r#"{"cpus":4}"#), web_app("shop", "", r#"{"cpus":4}"#)];
    let fleet = Fleet::new(&["web"], &apps, &format!(r#"{},"place":[{{"workload":"app:mail/process:web",{WAKING}}}]"#, POOL.replace("SPEND", "")))?;
    let placement = fleet.placement()?;
    assert_eq!((hosts(&placement, "mail")?, hosts(&placement, "shop")?), (counted(&[]), counted(&[("web", 1)])));
    let run = placement.processes.iter().find(|run| run.process.app.name().as_ref() == "mail").ok_or(Failure::Missing("process"))?;
    assert_eq!(run.on.hosts().map(|machine| machine.name().to_string()).collect::<Vec<_>>(), ["burst-1", "burst-2", "burst-3", "web"]);
    assert_eq!((run.on.copies(), placement.unmet.len()), (0, 0));
    Ok(())
}

// --- [RULES_OF_APPS]

#[test]
fn a_rule_of_an_app_places_and_counts_its_process_and_takes_its_volume_along() -> Result<(), Failure> {
    let apps = [web_app("notes", "", r#"{"mounts":{"/data":"volume:notes"}}"#), web_app("mail", "", "{}"), web_app("shop", "", "{}")];
    let place = r#"[{"workload":"app:notes","on":"cluster:main"},{"workload":"app:mail","on":"machine:web","replicas":3}]"#;
    let fields = format!(r#""clusters":[{{"id":"cluster:main","distribution":{{"kubernetes":{{}}}}}}],"volumes":[{{"id":"volume:notes","size":"1 GiB"}}],"place":{place}"#);
    let document = decode(&backend("", &["box", "web"], &apps, &format!(",{fields}")))?;
    let intent = placement::placed(&document, target(&document)?, &NativeNames::default()).map_err(PlanError::Refused)?;
    let located = |on: &Candidates| (on.cluster().map(ToString::to_string).into_iter().chain(on.machines().map(ToString::to_string)).collect::<Vec<_>>().join(" "), on.count());
    let processes = intent.processes.iter().map(|run| (run.process.app.name().to_string(), located(&run.on))).collect::<BTreeMap<_, _>>();
    let wanted = [("mail", "machine:web", 3), ("notes", "cluster:main", 1), ("shop", "machine:box machine:web", 1)];
    assert_eq!(processes, wanted.map(|(app, on, copies)| (app.to_owned(), (on.to_owned(), copies))).into());
    assert_eq!(intent.resources.volumes.iter().map(|volume| located(&volume.on)).collect::<Vec<_>>(), [("cluster:main".to_owned(), 1)]);
    Ok(())
}

fn mounting(place: &str) -> Result<Fleet, Failure> {
    let apps = ["notes", "mail"].map(|app| web_app(app, "", r#"{"mounts":{"/data":"volume:notes"}}"#));
    let fields = format!(r#""clusters":[{{"id":"cluster:main","distribution":{{"kubernetes":{{}}}}}}],"volumes":[{{"id":"volume:notes","size":"1 GiB"}}],"place":[{place}]"#);
    Fleet::new(&["web"], &apps, &fields)
}

fn refusals(fleet: &Fleet) -> Result<Vec<PlacementConflict>, Failure> {
    match fleet.placement() {
        Err(Failure::Plan(PlanError::Conflicts(conflicts))) => Ok(Vec::from(conflicts)),
        placement => Ok(placement?.refused.into_values().flatten().collect()),
    }
}

#[rstest]
#[case::whose_volume_has_a_rule_of_its_own(r#"{"workload":"volume:notes","on":"cluster:main"}"#, "notes", None, Some("cluster:main"))]
#[case::that_enters_a_cluster_alone(r#"{"workload":"volume:notes","on":"machine:web"},{"workload":"app:notes","on":"cluster:main"}"#, "notes", Some("cluster:main"), None)]
#[case::that_shares_it_with_an_app_in_a_cluster(r#"{"workload":"app:notes","on":"cluster:main"}"#, "mail", None, Some("cluster:main"))]
fn a_program_starts_only_where_the_volume_is_that_it_mounts(#[case] place: &str, #[case] app: &str, #[case] cluster: Option<&str>, #[case] held: Option<&str>) -> Result<(), Failure> {
    let refused = refusals(&mounting(place)?)?;
    let [cluster, held] = [cluster.map(str::parse).transpose()?, held.map(str::parse).transpose()?];
    assert!(refused.contains(&PlacementConflict::Apart { workload: process(app)?, cluster, volume: "volume:notes".parse()?, held }), "{refused:?}");
    Ok(())
}

#[test]
fn an_app_stays_in_its_cluster_while_its_volume_has_files_there() -> Result<(), Failure> {
    let mut fleet = mounting("")?;
    fleet.evidence.clustered.insert("volume:notes".parse()?, ("cluster:main".parse()?, 1));
    let refused = refusals(&fleet)?;
    assert!(refused.contains(&PlacementConflict::Stored { workload: "volume:notes".parse()?, at: "cluster:main".parse()?, to: "a machine".to_owned() }), "{refused:?}");
    Ok(())
}

// --- [CLUSTERS]

#[rstest]
#[case::at_its_fewest(1)]
#[case::during_a_peak(7)]
fn what_runs_beside_the_pods_of_a_member_counts_a_range_at_its_most(#[case] desired: usize) -> Result<(), Failure> {
    let apps = [web_app("api", "", r#"{"cpus":0.5,"memory":"256MiB"}"#), web_app("mail", "", r#"{"cpus":0.1,"memory":"64MiB"}"#)];
    let place = format!(r#""place":[{{"workload":"app:api/process:web","on":"machine:web"}},{}]"#, ranged(&["mail"]));
    let reserved = Fleet::new(&["box", "web"], &apps, &place)?.desiring(&[("mail", desired)])?.placement()?.reserved;
    let amounts = reserved.into_iter().map(|(machine, held)| (machine.name().to_string(), (held.compute.cpus.map(f64::from), held.compute.memory.map(|size| size.0.get() >> 20), held.unstated)));
    let want = [("box", (Some(1.0), Some(640), BTreeMap::new())), ("web", (Some(1.5), Some(896), BTreeMap::new()))];
    assert_eq!(amounts.collect::<BTreeMap<_, _>>(), want.map(|(machine, held)| (machine.to_owned(), held)).into());
    Ok(())
}

#[rstest]
#[case::nobody_knows(None, None, &[Resource::Cpu, Resource::Memory])]
#[case::another_machine_shows(Some("64MiB"), Some("640MiB"), &[Resource::Cpu])]
fn a_range_without_stated_amounts_takes_those_of_another_machine_or_is_named(#[case] seen: Option<&str>, #[case] held: Option<&str>, #[case] unstated: &[Resource]) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"postgres","on":"machine:web"}},{{"workload":"app:mail/process:web",{WAKING}}}]"#);
    let mut fleet = Fleet::new(&["box", "web"], &[web_app("mail", MAIL, "{}")], &place)?;
    let limits = Compute { memory: seen.map(str::parse).transpose()?, .. };
    fleet.evidence.compute.insert(process("mail")?, BTreeMap::from([("web".parse()?, limits)]));
    let reserved = fleet.placement()?.reserved.remove(&Id::parse_name("box")?).ok_or(Failure::Missing("reservation"))?;
    let unstated = unstated.iter().map(|&resource| Ok((resource, BTreeSet::from([process("mail")?])))).collect::<Result<_, Failure>>()?;
    assert_eq!(reserved, Reserved { compute: Compute { memory: held.map(str::parse).transpose()?, .. }, unstated });
    Ok(())
}

#[test]
fn a_member_of_a_cluster_holds_what_its_scheduler_leaves_and_no_more() -> Result<(), Failure> {
    let clusters = r#""clusters":[{"id":"cluster:main","distribution":{"k3s":{"version":"v1.37.4+k3s1","servers":["machine:box"]}}}]"#;
    let place = format!(r#""place":[{{"workload":"instance:main","on":"machine:box"}},{{"workload":"app:mail/process:web","on":["machine:box","machine:web"],{RANGE}}}]"#);
    let fields = format!(r#"{OFFICE},{clusters},"instances":[{{"service":"postgres","id":"instance:main"}}],{place}"#);
    let fleet = Fleet::new(&["box", "web"], &[web_app("mail", DB, r#"{"cpus":0.1}"#)], &fields)?.desiring(&[("mail", 20)])?;
    let placement = fleet.with("web", |limits| limits.availability = Availability::Cordoned)?.placement()?;
    assert_eq!(hosts(&placement, "mail")?, counted(&[("box", 10)]));
    let is_shared = |limit: &PlacementConflict| matches!(limit, PlacementConflict::Unsuitable { machine, .. } if machine.as_ref() == "box");
    assert!(placement.unmet.values().flat_map(|unmet| &unmet.limits).any(is_shared), "{:?}", placement.unmet);
    let budgets = placement.memory.get(&"instance:main".parse()?).into_iter().flat_map(BTreeMap::values).map(|budget| budget.0.get() >> 20);
    assert_eq!(budgets.collect::<Vec<_>>(), [512]);
    Ok(())
}

#[test]
fn an_app_moves_into_a_cluster_and_back_only_when_it_is_applied_itself() -> Result<(), Failure> {
    let shop = r#"{"id":"app:shop","source":{"node":{"path":"shop"}},"processes":{"web":{"port":3000},"work":{},"migrate":{"run":"release"}}}"#;
    let apps = [shop.to_owned(), web_app("blog", "", "{}")];
    let clusters = r#""clusters":[{"id":"cluster:main","distribution":{"kubernetes":{}}}]"#;
    let stated = |rules: &str| decode(&backend("", &["web"], &apps, &format!(r#",{clusters},"place":[{rules}]"#)));
    let (here, there) = (stated("")?, stated(r#"{"workload":"app:shop","on":"cluster:main"}"#)?);
    let machines = observed(target(&here)?);
    let applied = |document: &Document, app: &str, evidence: &Evidence| Ok::<_, Failure>(changed(document, target(document)?, Change { chosen: Some(nebts![app.parse()?]), .. }, evidence.clone())?);
    let places =
        |placement: &Placement| placement.processes.iter().map(|run| (run.process.to_string(), run.on.targets().map(|(on, _)| on.to_string()).collect())).collect::<BTreeMap<String, Vec<String>>>();

    let on_machines = solved(&here, target(&here)?, machines.clone())?;
    let before = deployed(&on_machines, machines.clone());
    let in_cluster = applied(&there, "app:shop", &before)?;
    let after = deployed(&in_cluster, machines);
    let wanted = [("blog", "web", "machine:web"), ("shop", "migrate", "cluster:main"), ("shop", "web", "cluster:main"), ("shop", "work", "cluster:main")];
    assert_eq!(places(&in_cluster), wanted.map(|(app, process, on)| (format!("app:{app}/process:{process}"), vec![on.to_owned()])).into());
    assert_eq!(places(&applied(&there, "app:blog", &before)?), places(&on_machines), "a new rule moves nothing before its app is applied");
    assert_eq!(places(&applied(&here, "app:blog", &after)?), places(&in_cluster), "a rule that is gone moves nothing before its app is applied");
    assert_eq!(places(&applied(&here, "app:shop", &after)?), places(&on_machines));
    Ok(())
}

// --- [POOLS]

#[rstest]
#[case::none_while_the_others_have_room(2, "", &[("web", 2)])]
#[case::the_first_ones_once_they_are_full(4, "", &[("burst-1", 2), ("web", 2)])]
#[case::as_many_as_the_limit_pays_for(8, r#","spend":{"amount":6,"currency":"EUR","per":"hour"}"#, &[("burst-1", 2), ("burst-2", 2), ("web", 2)])]
#[case::as_many_as_a_month_at_their_cap_pays_for(8, r#","spend":{"amount":4000,"currency":"EUR","per":"month"}"#, &[("burst-1", 2), ("burst-2", 2), ("web", 2)])]
fn demand_orders_the_fewest_members_in_the_order_of_their_numbers(#[case] desired: usize, #[case] spend: &str, #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", spend), ranged(&["mail"]));
    let mut fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &fields)?.desiring(&[("mail", desired)])?;
    let cost = Some(rate(3)?.capped(2_000.into()).map_err(|_| Failure::Missing("rate"))?);
    fleet.evidence.machines.values_mut().for_each(|limits| limits.cost = cost);
    let placement = fleet.placement()?;
    assert_eq!(hosts(&placement, "mail")?, counted(want));
    let is_limited = placement.unmet.values().flat_map(|unmet| &unmet.limits).any(|limit| matches!(limit, PlacementConflict::Spend { members: 2, .. }));
    assert_eq!(is_limited, !spend.is_empty());
    Ok(())
}

#[test]
fn a_member_on_its_way_out_comes_back_before_another_is_ordered() -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", ""), ranged(&["mail"]));
    let fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &fields)?.desiring(&[("mail", 4)])?;
    let fleet = fleet.with("burst-3", |limits| limits.availability = Availability::Retiring)?;
    assert_eq!(hosts(&fleet.placement()?, "mail")?, counted(&[("burst-3", 2), ("web", 2)]));
    Ok(())
}

#[test]
fn members_a_pool_keeps_are_those_it_has_whatever_their_number() -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", r#","min":1"#), ranged(&["mail"]));
    let fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &fields)?.desiring(&[("mail", 4)])?;
    let fleet = fleet.with("burst-2", |limits| limits.availability = Availability::Active)?;
    assert_eq!(hosts(&fleet.placement()?, "mail")?, counted(&[("burst-2", 2), ("web", 2)]));
    Ok(())
}

#[rstest]
#[case::in_service(Availability::Active, &[("burst-1", 1), ("web", 1)])]
#[case::cordoned(Availability::Cordoned, &[("web", 2)])]
fn the_least_of_a_pool_is_the_member_in_use_whichever_app_is_asked_about(#[case] used: Availability, #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{{"workload":"app:mail/process:web","replicas":2}}]"#, POOL.replace("SPEND", r#","min":1"#));
    let apps = ["mail", "video"].map(|name| web_app(name, "", r#"{"cpus":1}"#));
    let fleet = Fleet::new(&["web"], &apps, &fields)?.running("mail", &[("web", 2)])?.running("video", &[("burst-1", 1)])?;
    let fleet = fleet.with("burst-1", |limits| limits.availability = used)?.with("burst-2", |limits| limits.availability = Availability::Active)?;
    let placement = changed(&fleet.document, target(&fleet.document)?, Change { chosen: Some(nebts!["app:mail".parse()?]), .. }, fleet.evidence)?;
    assert_eq!(hosts(&placement, "mail")?, counted(want));
    Ok(())
}

#[test]
fn copies_that_need_several_members_take_them_from_different_zones() -> Result<(), Failure> {
    let pool = POOL.replace("SPEND", "");
    let burst = pool.trim_start_matches(r#""machinePools":["#).trim_end_matches(']');
    let place = r#""place":[{"workload":"app:mail/process:web","replicas":3}]"#;
    let fields = format!(r#""machinePools":[{burst},{}],{place}"#, burst.replace("burst", "peak"));
    let fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":4}"#)], &fields)?;
    let fleet = (1..=3).flat_map(|number| [(format!("burst-{number}"), "vienna"), (format!("peak-{number}"), "graz")]).try_fold(fleet, |fleet, (member, site)| {
        let site = FailureDomain::Site(site.parse()?);
        fleet.with(&member, |limits| limits.failure_domain = Some(site))
    })?;
    assert_eq!(hosts(&fleet.placement()?, "mail")?, counted(&[("burst-1", 1), ("peak-1", 1), ("web", 1)]));
    Ok(())
}

#[test]
fn a_reviewed_place_on_a_later_member_stays_while_an_earlier_one_is_left() -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", ""), ranged(&["mail", "video"]));
    let apps = ["mail", "video"].map(|name| web_app(name, "", r#"{"cpus":2}"#));
    let mut fleet = Fleet::new(&["web"], &apps, &fields)?.desiring(&[("video", 2)])?;
    let reviewed = [("machine:burst-2", 2), ("machine:web", 1)].map(|(machine, copies)| Ok::<_, Failure>((machine.parse()?, copies)));
    fleet.evidence.assigned.insert(process("mail")?, Assignment::Machines(reviewed.into_iter().collect::<Result<_, _>>()?));
    let placement = fleet.placement()?;
    assert_eq!([hosts(&placement, "mail")?, hosts(&placement, "video")?], [counted(&[("burst-2", 2), ("web", 1)]), counted(&[("burst-1", 1), ("web", 1)])]);
    Ok(())
}

#[test]
fn members_that_cost_already_count_against_the_limit_of_their_pool() -> Result<(), Failure> {
    let spend = r#","spend":{"amount":6,"currency":"EUR","per":"hour"}"#;
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", spend), ranged(&["mail"]));
    let mut fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &fields)?.desiring(&[("mail", 8)])?;
    let cost = Some(rate(3)?);
    fleet.evidence.machines.values_mut().for_each(|limits| limits.cost = cost);
    let fleet = fleet.with("burst-2", |limits| limits.availability = Availability::Cordoned)?;
    assert_eq!(hosts(&fleet.placement()?, "mail")?, counted(&[("burst-1", 2), ("web", 2)]));
    Ok(())
}

#[test]
fn a_reserved_instance_leaves_the_quota_to_the_other_members() -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", ""), ranged(&["mail"]));
    let mut fleet = Fleet::new(&["web"], &[web_app("mail", "", r#"{"cpus":2}"#)], &fields)?.desiring(&[("mail", 8)])?;
    let members = ["machine:burst-1", "machine:burst-2", "machine:burst-3"].map(str::parse::<Address>).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    let quota = |reservations| Quota { scope: "fra1".to_owned(), name: "vcpus".to_owned(), remaining: 2, orders: members.iter().map(|member| (member.clone(), 2)).collect(), reservations };
    let machines = |fleet: &Fleet| hosts(&fleet.placement()?, "mail").map(|hosts| hosts.len());
    fleet.evidence.quotas = vec![quota(Vec::new())];
    let plain = machines(&fleet)?;
    fleet.evidence.quotas = vec![quota(vec![Reservation { orders: members.clone(), available: 1, units: 2 }])];
    assert_eq!([plain, machines(&fleet)?], [2, 3]);
    Ok(())
}

// --- [MACHINES]

#[rstest]
#[case::a_range_that_fits_elsewhere(&["box", "web"], RANGE, Some(2), &[("box", 1)], Some(&[("web", 2)][..]))]
#[case::a_range_that_needs_every_place(&["box", "web"], RANGE, Some(4), &[("box", 1)], Some(&[("box", 1), ("web", 2)][..]))]
#[case::a_fixed_count_that_runs_on_the_only_host(&["box"], r#""replicas":1"#, None, &[("box", 1)], Some(&[("box", 1)][..]))]
#[case::a_fixed_count_above_what_the_only_host_runs(&["box"], r#""replicas":2"#, None, &[("box", 1)], None)]
#[case::one_for_each_of_the_others(&["box", "web"], r#""replicas":"each""#, None, &[], Some(&[("web", 1)][..]))]
#[case::one_for_each_that_has_one(&["box", "web"], r#""replicas":"each""#, None, &[("box", 1)], Some(&[("box", 1), ("web", 1)][..]))]
#[case::one_for_each_of_none(&["box"], r#""replicas":"each""#, None, &[], None)]
fn a_cordoned_machine_takes_no_copy_and_keeps_those_that_fit_nowhere_else(
    #[case] machines: &[&str],
    #[case] rule: &str,
    #[case] desired: Option<usize>,
    #[case] running: &[(&str, usize)],
    #[case] want: Option<&[(&str, usize)]>,
    #[values(Availability::Cordoned, Availability::Retiring)] leaving: Availability,
) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:mail/process:web",{rule}}}]"#);
    let fleet = Fleet::new(machines, &[web_app("mail", "", r#"{"cpus":2}"#)], &place)?.running("mail", running)?.desiring(desired.map(|copies| ("mail", copies)).as_slice())?;
    assert_eq!(placed(&fleet.with("box", |limits| limits.availability = leaving)?, "mail")?, want.map(counted));
    Ok(())
}

#[rstest]
#[case::one_that_is_lost(Availability::Lost, Some(&[("web", 1)][..]))]
#[case::one_that_did_not_answer(Availability::Unreachable, None)]
fn one_copy_for_each_machine_counts_without_a_lost_one(
    #[case] away: Availability,
    #[case] want: Option<&[(&str, usize)]>,
    #[values(&[], &["machine:box", "machine:web"])] recorded: &[&str],
) -> Result<(), Failure> {
    let place = r#""place":[{"workload":"app:mail/process:web","replicas":"each"}]"#;
    let mut fleet = Fleet::new(&["box", "web"], &[web_app("mail", "", "{}")], place)?.running("mail", &[("box", 1)])?;
    let recorded = recorded.iter().map(|machine| Ok((machine.parse()?, 1))).collect::<Result<BTreeMap<_, _>, Failure>>()?;
    fleet.evidence.assigned =
        Some(recorded).filter(|machines| !machines.is_empty()).map(|machines| Ok::<_, Failure>((process("mail")?, Assignment::Machines(machines)))).into_iter().collect::<Result<_, _>>()?;
    assert_eq!(placed(&fleet.with("box", |limits| limits.availability = away)?, "mail")?, want.map(counted));
    Ok(())
}

#[test]
fn one_copy_for_each_machine_counts_those_it_is_assigned_to() -> Result<(), Failure> {
    let place = r#""place":[{"workload":"app:mail/process:web","replicas":"each"}]"#;
    let mut fleet = Fleet::new(&["box", "web"], &[web_app("mail", "", "{}")], place)?;
    fleet.evidence.assigned.insert(process("mail")?, Assignment::Machines(BTreeMap::from([("machine:web".parse()?, 1)])));
    assert_eq!(placed(&fleet, "mail")?, Some(counted(&[("web", 1)])), "a machine that gave its copy up counts no more");
    Ok(())
}

#[rstest]
#[case::wherever_it_may_run("", false)]
#[case::where_it_leaves_that_machine_out(r#","on":"machine:web""#, true)]
fn a_machine_a_caller_may_run_on_has_room_for_its_proxy(#[case] rule: &str, #[case] is_placed: bool) -> Result<(), Failure> {
    let apps = [web_app("api", "", r#"{"port":8080}"#), web_app("blog", "", r#"{"memory":"256MiB"}"#), web_app("shop", r#""api":{"process":"app:api/process:web"}"#, "{}")];
    let places = [("api", "web"), ("blog", "box")].map(|(app, on)| format!(r#"{{"workload":"app:{app}/process:web","on":"machine:{on}"}}"#));
    let place = format!(r#"{OFFICE},"place":[{},{{"workload":"app:shop/process:web"{rule}}}]"#, places.join(","));
    let placement = Fleet::new(&["box", "web"], &apps, &place)?.with("box", |limits| limits.memory_bytes = Some(256 << 20))?.placement()?;
    assert_eq!(placement.refused.keys().map(ToString::to_string).collect::<Vec<_>>(), if is_placed { Vec::new() } else { vec!["app:shop"] });
    let proxy = "instance:reverse-proxy-box".parse::<Address>()?;
    let is_short = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Capacity { resource: Resource::Memory, needed, .. } if needed.get(&proxy) == Some(&(64 << 20)));
    assert_eq!(placement.refused.values().flatten().any(is_short), !is_placed, "{:?}", placement.refused);
    Ok(())
}

#[test]
fn copies_go_to_places_that_fail_apart() -> Result<(), Failure> {
    let fleet = Fleet::new(&["box", "far", "web"], &[web_app("shop", "", "{}")], r#""place":[{"workload":"app:shop/process:web","replicas":2}]"#)?;
    let sites = [("box", "vienna"), ("far", "graz"), ("web", "vienna")];
    let fleet = sites.into_iter().try_fold(fleet, |fleet, (machine, site)| {
        let site = FailureDomain::Site(site.parse()?);
        fleet.with(machine, |limits| limits.failure_domain = Some(site))
    })?;
    let placed = hosts(&fleet.placement()?, "shop")?;
    assert_eq!((placed.get("far"), placed.len()), (Some(&1), 2), "{placed:?}");
    Ok(())
}

#[test]
fn copies_spread_again_once_a_machine_is_back() -> Result<(), Failure> {
    let fleet = Fleet::new(&["box", "web"], &[web_app("shop", "", "{}")], r#""place":[{"workload":"app:shop/process:web","replicas":2}]"#)?;
    assert_eq!(hosts(&fleet.running("shop", &[("web", 2)])?.placement()?, "shop")?, counted(&[("box", 1), ("web", 1)]));
    Ok(())
}

#[rstest]
#[case::while_demand_needs_it(2, &[("web", 2)], &[("burst-1", 1), ("web", 1)])]
#[case::once_the_others_have_room(1, &[("burst-1", 1), ("web", 1)], &[("web", 1)])]
fn copies_do_not_spread_to_a_member_that_demand_alone_opened(#[case] desired: usize, #[case] running: &[(&str, usize)], #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:mail/process:web","replicas":2}},{}]"#, ranged(&["shop"]));
    let apps = [web_app("mail", "", r#"{"cpus":1}"#), web_app("shop", "", r#"{"cpus":2}"#)];
    let fleet = Fleet::new(&["web"], &apps, &format!("{},{place}", POOL.replace("SPEND", "")))?.desiring(&[("shop", desired)])?;
    let fleet = fleet.running("mail", running)?.running("shop", &[("web", 1)])?.with("burst-1", |limits| limits.availability = Availability::Active)?;
    let placement = fleet.placement()?;
    assert_eq!([hosts(&placement, "mail")?, hosts(&placement, "shop")?], [counted(&[("web", 2)]), counted(want)]);
    Ok(())
}

#[rstest]
#[case::beside_a_member_nobody_ordered("burst-1", Availability::Unordered, &["box", "web"])]
#[case::on_a_new_member_before_its_first_copy("burst-1", Availability::Active, &["box", "burst-1", "web"])]
#[case::on_a_cordoned_machine("box", Availability::Cordoned, &["box", "web"])]
#[case::beside_a_machine_that_gives_no_answer("box", Availability::Unreachable, &["web"])]
fn a_shared_volume_stands_wherever_a_range_may_start_a_copy_and_reaches_its_files(
    #[case] machine: &str,
    #[case] state: Availability,
    #[case] want: &[&str],
    #[values(1, 5)] desired: usize,
) -> Result<(), Failure> {
    let office = r#""networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box","machine-pool:burst"]}]}]"#;
    let storage = r#""sharedFilesystems":[{"id":"shared-filesystem:media","source":{"aws.efs":{"region":"eu-central-1","subnets":["subnet-1"]}}}],
        "volumes":[{"id":"volume:files","storage":"shared-filesystem:media","access":"shared"}]"#;
    let fields = format!(r#"{office},{storage},{},"place":[{}]"#, POOL.replace("SPEND", ""), ranged(&["shop"]));
    let mut fleet = Fleet::new(&["box", "far", "web"], &[web_app("shop", "", r#"{"cpus":0.1,"mounts":{"/media":"volume:files"}}"#)], &fields)?.desiring(&[("shop", desired)])?;
    let client = Address::from(&Id::<{ Kind::Machine }>::parse_name("web")?);
    let beside = fleet.evidence.hosts.iter().find(|host| host.id == client).cloned().ok_or(Failure::Missing("host"))?;
    let interfaces =
        beside.interfaces.iter().cloned().map(|interface| Interface { attachment: Attachment { address: interface.attachment.range.hosts().nth(100), ..interface.attachment }, ..interface });
    let target = Host { id: "shared-filesystem:media".parse()?, addresses: BTreeSet::new(), interfaces: interfaces.collect(), ..beside };
    fleet.evidence.hosts.push(target);
    let placement = fleet.with(machine, |limits| limits.availability = state)?.placement()?;
    let places = placement.resources.volumes.iter().flat_map(|volume| &volume.on).map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!((hosts(&placement, "shop")?.values().sum::<usize>(), places), (desired, want.iter().map(|name| format!("machine:{name}")).collect()));
    Ok(())
}

#[rstest]
#[case::joined_by_a_network(OFFICE, true)]
#[case::on_machines_nothing_joins(r#""networks":[]"#, false)]
fn a_sleeping_worker_needs_a_machine_from_which_it_reaches_its_queue(#[case] network: &str, #[case] is_placed: bool) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:mail/process:web","on":"machine:web",{WAKING}}},{{"workload":"instance:main","on":"machine:box"}}]"#);
    let fields = format!(r#"{network},"instances":[{{"service":"postgres","id":"instance:main"}}],{place}"#);
    let refused = Fleet::new(&["box", "web"], &[web_app("mail", MAIL, "{}")], &fields)?.placement()?.refused.into_values().flatten();
    let refused = refused.filter(|conflict| matches!(conflict, PlacementConflict::Unreachable { .. })).collect::<Vec<_>>();
    let unreached = PlacementConflict::Unreachable { workload: process("mail")?, machine: "web".parse()?, destination: "instance:main".to_owned() };
    assert_eq!(refused, if is_placed { Vec::new() } else { vec![unreached] });
    Ok(())
}

#[test]
fn admission_refuses_a_sleeping_worker_that_reaches_its_queue_no_more() -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:mail/process:web","on":"machine:web",{WAKING}}},{{"workload":"instance:main","on":"machine:box"}}]"#);
    let fields = format!(r#"{OFFICE},"instances":[{{"service":"postgres","id":"instance:main"}}],{place}"#);
    let fleet = Fleet::new(&["box", "web"], &[web_app("mail", MAIL, "{}")], &fields)?;
    let placement = fleet.placement()?;
    placement.admit(&fleet.evidence).result?;
    let Err(PlanError::Conflicts(conflicts)) = placement.admit(&Evidence { hosts: Vec::new(), ..fleet.evidence }).result else { return Err(Failure::Missing("refusal")) };
    let unreached = PlacementConflict::Unreachable { workload: process("mail")?, machine: "web".parse()?, destination: "instance:main".to_owned() };
    assert_eq!(conflicts.into_iter().collect::<Vec<_>>(), [unreached]);
    Ok(())
}

#[test]
fn a_sleeping_worker_wakes_beside_its_volume() -> Result<(), Failure> {
    let fields = format!(r#"{OFFICE},"volumes":[{{"id":"volume:mail"}}],"place":[{{"workload":"app:mail/process:web",{WAKING}}}]"#);
    let mut fleet = Fleet::new(&["box", "web"], &[web_app("mail", MAIL, r#"{"mounts":{"/data":"volume:mail"}}"#)], &fields)?;
    fleet.evidence.retained.insert("volume:mail".parse()?, BTreeSet::from(["web".parse()?]));
    let places = fleet.placement()?.processes.into_iter().map(|run| run.on).collect::<Vec<_>>();
    assert_eq!(places, [Assignment::Machines(BTreeMap::from([("machine:web".parse()?, 0)]))]);
    Ok(())
}

#[rstest]
#[case::joined_by_a_network(OFFICE, true)]
#[case::on_machines_nothing_joins(r#""networks":[]"#, false)]
fn standbys_take_a_machine_each_and_their_app_reaches_every_one(#[case] network: &str, #[case] is_placed: bool) -> Result<(), Failure> {
    let fields = format!(r#"{network},"instances":[{{"service":"postgres","id":"instance:main","standbys":{{"count":1}}}}]"#);
    let placement = Fleet::new(&["box", "web"], &[web_app("shop", DB, "{}")], &fields)?.placement()?;
    let instance = placement.instance(&"instance:main".parse()?).ok_or(Failure::Missing("instance"))?;
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { destination, .. } if destination == "instance:main");
    assert_eq!((instance.hosting.machines().count(), placement.refused.values().flatten().any(is_apart)), (2, !is_placed), "{:?}", placement.refused);
    Ok(())
}

#[rstest]
#[case::where_each_has_data(1, &["box", "web"], &["box"])]
#[case::before_the_last_one_has_data(2, &["box", "web"], &["box", "yard"])]
#[case::before_any_other_has_data(2, &["web"], &["box", "yard"])]
fn a_server_on_a_lost_machine_waits_there_and_the_others_have_their_places(#[case] standbys: usize, #[case] stored: &[&str], #[case] want: &[&str]) -> Result<(), Failure> {
    let office = OFFICE.replace(r#""machine:box"]"#, r#""machine:box","machine:yard"]"#);
    let fields = format!(r#"{office},"instances":[{{"service":"postgres","id":"instance:main","standbys":{{"count":{standbys}}}}}]"#);
    let mut fleet = Fleet::new(&["box", "web", "yard"], &[web_app("shop", DB, "{}")], &fields)?.with("web", |limits| limits.availability = Availability::Lost)?;
    fleet.evidence.retained.insert("instance:main".parse()?, stored.iter().map(|machine| machine.parse()).collect::<Result<_, _>>()?);
    let placement = fleet.placement()?;
    let on = placement.instance(&"instance:main".parse()?).into_iter().flat_map(|instance| instance.hosting.machines()).map(|machine| machine.name().to_string()).collect::<Vec<_>>();
    assert_eq!(on, want, "{:?}", placement.refused);
    Ok(())
}

// --- [CALLS]

#[rstest]
#[case::where_it_has_to_run(r#","on":"machine:web""#, Availability::Unordered, &["web"])]
#[case::wherever_it_may_run("", Availability::Unordered, &["box", "web"])]
#[case::on_a_new_member_before_its_first_copy("", Availability::Active, &["box", "burst-1", "web"])]
fn every_machine_of_a_caller_gets_the_proxy_that_leads_to_the_called_process(#[case] rule: &str, #[case] member: Availability, #[case] want: &[&str]) -> Result<(), Failure> {
    let apps = [web_app("api", "", r#"{"port":8080}"#), web_app("shop", r#""api":{"process":"app:api/process:web"}"#, "{}")];
    let place = format!(r#""place":[{{"workload":"app:api/process:web","on":"machine:box"}},{{"workload":"app:shop/process:web"{rule}}}]"#);
    let fleet = Fleet::new(&["box", "web"], &apps, &format!("{OFFICE},{},{place}", POOL.replace("SPEND", "")))?;
    let placement = fleet.with("burst-1", |limits| limits.availability = member)?.placement()?;
    let machines = want.iter().map(|name| Id::<{ Kind::Machine }>::parse_name(name)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(placement.called, BTreeMap::from([(process("api")?, machines.iter().cloned().map(ComputeTarget::Machine).collect())]));
    let proxies = placement.allocations().filter(|held| *held.workload == proxy(held.machine)).map(|held| held.machine.clone());
    assert_eq!(proxies.collect::<Vec<_>>(), machines);
    Ok(())
}

#[test]
fn a_caller_alone_gets_a_place_while_what_it_calls_runs_on_every_machine() -> Result<(), Failure> {
    let apps = [web_app("api", "", r#"{"port":8080}"#), web_app("shop", r#""api":{"process":"app:api/process:web"}"#, "{}")];
    let place = r#""place":[{"workload":"app:api/process:web","replicas":"each"}]"#;
    let fleet = Fleet::new(&["box", "web"], &apps, &format!("{OFFICE},{place}"))?.running("api", &[("box", 1), ("web", 1)])?;
    let placement = changed(&fleet.document, target(&fleet.document)?, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, fleet.evidence)?;
    assert_eq!(hosts(&placement, "shop")?.values().sum::<usize>(), 1, "no machine is nearer to it than another: {}", placement.selection);
    Ok(())
}

// --- [DATABASES]

#[test]
fn a_database_limits_the_copies_of_its_clients_to_its_connections() -> Result<(), Failure> {
    let place = format!(r#""place":[{}]"#, ranged(&["mail"]));
    let mut fleet = Fleet::new(&["web"], &[web_app("mail", DB, r#"{"cpus":0.1}"#)], &place)?.desiring(&[("mail", 5)])?;
    fleet.evidence.connections = BTreeMap::from([("app:mail/database:db".parse()?, 3)]);
    let placement = fleet.placement()?;
    assert_eq!(hosts(&placement, "mail")?, counted(&[("web", 3)]));
    let limits = placement.unmet.into_values().flat_map(|unmet| unmet.limits).collect::<Vec<_>>();
    assert_eq!(limits, [PlacementConflict::Connections { database: "app:mail/database:db".parse()?, copies: 4, most: 3 }]);
    Ok(())
}

#[test]
fn copies_of_an_app_in_a_cluster_and_on_a_machine_share_the_connections_of_its_database() -> Result<(), Failure> {
    let mail = r#"{"id":"app:mail","source":{"node":{"path":"mail"}},"resources":{"db":{"postgres":{}}},"processes":{"web":{"cpus":0.1},"work":{}}}"#;
    let clusters = r#""clusters":[{"id":"cluster:main","distribution":{"kubernetes":{}}}]"#;
    let place = format!(r#""place":[{{"workload":"app:mail/process:web","on":"cluster:main",{RANGE}}},{{"workload":"app:mail/process:work","replicas":2}}]"#);
    let mut fleet = Fleet::new(&["web"], &[mail.to_owned()], &format!("{clusters},{place}"))?.desiring(&[("mail", 5)])?;
    let database = "app:mail/database:db".parse::<Address>()?;
    fleet.evidence.connections = BTreeMap::from([(database.clone(), 6)]);
    let placement = fleet.placement()?;
    let copies = placement.processes.iter().map(|run| (run.process.process.to_string(), run.on.copies())).collect::<BTreeMap<_, _>>();
    assert_eq!(copies, BTreeMap::from([("web".to_owned(), 4), ("work".to_owned(), 2)]));
    let limits = placement.unmet.into_values().map(|unmet| (unmet.desired, unmet.placed, unmet.limits)).collect::<Vec<_>>();
    assert_eq!(limits, [(5, 4, vec![PlacementConflict::Connections { database, copies: 7, most: 6 }])]);
    Ok(())
}

// --- [RELEASES]

#[rstest]
#[case::two_beside_two(r#"{"cpus":1}"#, 2, Some(&[("web", 2)][..]))]
#[case::none_where_the_old_ones_fill_the_machine(r#"{"cpus":2}"#, 2, None)]
#[case::one_less_beside_the_copy_that_holds_the_port(r#"{"cpus":1,"port":3000}"#, 2, Some(&[("web", 1)][..]))]
fn a_release_starts_as_many_copies_as_fit_beside_the_present_ones(#[case] process_fields: &str, #[case] most: usize, #[case] want: Option<&[(&str, usize)]>) -> Result<(), Failure> {
    let fleet = Fleet::new(&["web"], &[web_app("shop", "", process_fields)], r#""place":[{"workload":"app:shop/process:web","replicas":2}]"#)?;
    let placement = fleet.placement()?;
    let evidence = deployed(&placement, fleet.evidence);
    assert_eq!(surging(&placement, most, &evidence)?, want.map(counted));
    Ok(())
}

#[test]
fn a_release_takes_room_where_the_copies_belong_since_a_peak() -> Result<(), Failure> {
    let fields = format!(r#"{},"place":[{}]"#, POOL.replace("SPEND", ""), ranged(&["shop"]));
    let fleet = Fleet::new(&["web"], &[web_app("shop", "", r#"{"cpus":1}"#)], &fields)?.desiring(&[("shop", 2)])?;
    let placement = fleet.placement()?;
    assert_eq!(hosts(&placement, "shop")?, counted(&[("web", 2)]));
    let fleet = fleet.running("shop", &[("burst-1", 1), ("web", 2)])?.with("burst-1", |limits| limits.availability = Availability::Active)?;
    let belongs = [("machine:burst-1", 2), ("machine:web", 2)].map(|(machine, copies)| Ok::<_, Failure>((machine.parse()?, copies)));
    let assigned = BTreeMap::from([(process("shop")?, Assignment::Machines(belongs.into_iter().collect::<Result<_, _>>()?))]);
    assert_eq!(surging(&placement, 4, &Evidence { assigned, ..fleet.evidence })?, Some(counted(&[("burst-1", 2), ("web", 2)])));
    Ok(())
}
