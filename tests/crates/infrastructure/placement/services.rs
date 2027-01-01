use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use zirbana::hosting::{self, HostedService};
use zirbana::literal;
use zirbana::provider::{aws, digitalocean};
use zirbana::reference::Address;
use zirbana_declarations::{App, Backend, Environment, Logs, Process, ProcessRun, ResourceKind, SelfHostedService, Unnamed};
use zirbana_declarations::{app, bucket, cache, cloudflare, daemon, environment, granted, identity, instance, kv, node, override_, place, postgres, queue, receive};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::FailureDomain;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Hosting;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::backends;

use crate::{Failure, Fleet, on, production, program, range, refusals, server, studio, web};

// --- [FIXTURES] ------------------------------------------------------------------------

fn storing() -> App { app("shop", node("shop")).resources("db", postgres()) }
fn uploading() -> App { app("shop", node("shop")).resources("files", bucket(Unnamed)) }
fn rds() -> zirbana_declarations::aws::Rds { zirbana_declarations::aws::rds("eu-west-1", "db.t4g.medium") }
fn managed() -> zirbana_declarations::digitalocean::Postgres { zirbana_declarations::digitalocean::postgres("fra1", "db-s-1vcpu-1gb") }
fn databases() -> zirbana_declarations::Instance { instance(ResourceKind::Postgres, "main") }
fn here(engine: ServiceEngine) -> Hosting { Hosting::Machines { engine, on: NEBTreeSet::new(literal!(Id<Machine>, "web")) } }
fn scheduling(production: Environment) -> Backend { studio(production).apps(app("shop", node("shop")).resources("db", postgres().extensions("pg_cron"))) }
fn left() -> Address { Address::from(&literal!(Id<Instance>, "blog")) }
fn running_server() -> Address { Address::from(&literal!(Id<Instance>, "main-app-shop-db")) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RESOLUTION]

#[property_test(config = ProptestConfig::with_cases(64))]
fn the_order_of_declarations_changes_nothing(#[strategy = backends()] backend: zirbana_placement_tests::Backend) {
    let mut reversed = backend.clone();
    reversed.document.apps.reverse();
    reversed.environment.instances.reverse();
    reversed.environment.machines.reverse();
    reversed.environment.place.reverse();
    reversed.environment.routes.reverse();
    let sorted = |backend: zirbana_placement_tests::Backend| {
        Fleet::from(backend).placed().map(|mut placement: Placement| {
            placement.processes.sort_by_cached_key(|run| run.process.clone());
            placement.resources.instances.sort_by_cached_key(|instance| instance.name.clone());
            placement.routes.sort_by_cached_key(ToString::to_string);
            placement
        })
    };
    prop_assert_eq!(sorted(reversed)?, sorted(backend)?);
}

#[test]
fn a_receiver_stores_what_others_send_and_counts_who_connects() -> Result<(), Failure> {
    let mail = queue("mail");
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("mail", &mail).resources("media", bucket("media"));
    let shop = shop.processes("web", Process::new()).processes("work", Process::new().cpus(1)).processes("migrate", Process::new().run(ProcessRun::release()));
    let blog = app("blog", node("blog")).resources("db", postgres()).resources("mail", receive(&mail)).resources("media", bucket("media"));
    let desk = app("desk", node("desk")).resources("mail", &mail);
    let rules = [place(shop.select("web")).replicas(3), place(shop.select("work")).replicas(range()), place(&desk).replicas(2)];
    let placement = Fleet::new(&studio(production(["web"]).place(rules)).apps([shop, blog, desk]))?.placed()?;
    let shares = placement.resources.instances.iter().flat_map(|instance| &instance.shares);
    let clients = shares.clone().map(|share| (share.owner.to_string(), share.replicas)).collect::<BTreeMap<_, _>>();
    let mail = shares.flat_map(|share| {
        share
            .kind
            .messages()
            .map(|message| (share.owner.to_string(), message.delivery.is_stored(), message.delivery.senders().map(|(owner, sender)| (owner.to_string(), sender.replicas)).collect_vec()))
    });
    assert_eq!(clients, [("app:blog/database:db", 1), ("app:shop/database:db", 24), ("bucket:media", 25)].map(|(owner, copies)| (owner.to_owned(), copies)).into());
    assert_eq!(mail.sorted_unstable().collect_vec(), [("app:blog/database:db".to_owned(), true, vec![("app:desk/queue:mail".to_owned(), 2)]), ("app:shop/database:db".to_owned(), false, Vec::new())]);
    Ok(())
}

#[test]
fn a_share_states_how_old_the_data_may_be_that_its_app_reads() -> Result<(), Failure> {
    let apps = [app("blog", node("blog")).resources("db", postgres()), app("shop", node("shop")).resources("db", postgres().max_staleness("10s"))];
    let placement = Fleet::new(&studio(production(["web"])).apps(apps))?.placed()?;
    let shares = placement.resources.instances.iter().flat_map(|instance| &instance.shares);
    let stated = shares.filter_map(|share| Some((share.owner.to_string(), share.kind.try_as_database_ref()?.max_staleness.map(|age| age.to_string()))));
    assert_eq!(stated.sorted().collect_vec(), [("app:blog/database:db".to_owned(), None), ("app:shop/database:db".to_owned(), Some("10s".to_owned()))]);
    Ok(())
}

#[test]
fn a_server_names_each_program_that_uses_it_also_one_without_a_place() -> Result<(), Failure> {
    let [blog, shop] = [("blog", 8), ("shop", 1)].map(|(name, cpus)| program(name, Process::new().cpus(cpus)).resources("media", bucket("media")));
    let placement = Fleet::new(&studio(production(["web"])).apps([blog, shop]))?.placed()?;
    let programs =
        placement.resources.instances.iter().filter(|instance| !instance.shares.is_empty()).map(|instance| placement.dependencies.consumers(&instance.address()).into_iter().cloned().collect_vec());
    assert_eq!((placement.refused.keys().map(ToString::to_string).collect_vec(), programs.collect_vec()), (vec!["app:blog".to_owned()], vec![vec![web("blog"), web("shop")]]));
    Ok(())
}

// --- [HOSTING]

#[rstest]
#[case::the_supplier_of_the_backend(studio(production(["web"])).hosted(cloudflare::object_storage()).apps(uploading()), Hosting::Provider { offering: HostedService::CloudflareR2 {}, major: None })]
#[case::the_machine_of_its_category_over_a_supplier(
    studio(production(["web"]).place(place(ResourceKind::Bucket).on(server("web")))).hosted(cloudflare::object_storage()).apps(uploading()),
    here(ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Seaweedfs))
)]
#[case::the_supplier_of_the_environment_over_that_of_the_backend(
    studio(production(["web"]).hosted(rds())).hosted(managed()).apps(storing()),
    Hosting::Provider { offering: HostedService::AwsRds(aws::Rds { region: "eu-west-1".parse()?, class: "db.t4g.medium".parse()?, .. }), major: None }
)]
#[case::the_supplier_of_the_instance_over_that_of_the_environment(
    studio(production(["web"]).hosted(rds()).instances(databases().major(18).hosted(managed()))).apps(storing()),
    Hosting::Provider { offering: HostedService::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".parse()?, size: "db-s-1vcpu-1gb".parse()?, .. }), major: NonZero::new(18) }
)]
#[case::the_machine_of_the_instance_over_that_of_its_category(
    studio(production(["box", "web"]).instances(databases()).place([
        place(storing()).on(server("web")), place(ResourceKind::Postgres).on(server("box")), place(databases()).on(server("web"))
    ])).apps(storing()),
    here(ServiceEngine::Postgres)
)]
#[case::the_server_of_its_app_over_one_for_all_others(
    studio(production(["box", "web"]).instances([databases(), instance(ResourceKind::Postgres, "own").serves(storing())]).place([
        place(databases()).on(server("box")), place(instance(ResourceKind::Postgres, "own")).on(server("web"))
    ])).apps(storing()),
    here(ServiceEngine::Postgres)
)]
#[case::the_chosen_object_storage(studio(production(["web"]).self_hosted(SelfHostedService::Rustfs)).apps(uploading()), here(ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Rustfs)))]
#[case::the_chosen_key_value_store(
    studio(production(["web"]).self_hosted(SelfHostedService::Redis)).apps(app("shop", node("shop")).resources("login", kv())), here(ServiceEngine::KeyValue(zirbana_valkey::Engine::Redis))
)]
fn a_request_goes_to(#[case] declared: Backend, #[case] want: Hosting) -> Result<(), Failure> {
    let instances = Fleet::new(&declared)?.placed()?.intent.resources.instances;
    assert_eq!(instances.into_iter().filter(|instance| !instance.shares.is_empty()).map(|instance| instance.hosting).collect_vec(), [want]);
    Ok(())
}

#[rstest]
#[case::a_major_version_that_the_catalog_lacks(studio(production(["web"]).instances(databases().major(20))), &["`instance:main` major"])]
#[case::an_engine_where_a_supplier_serves(
    studio(production(["web"]).self_hosted(SelfHostedService::Rustfs)).hosted(cloudflare::object_storage()).apps(uploading()), &["`environment:production` selfHosted"]
)]
#[case::workloads_without_a_machine(studio(environment("production")).apps(storing()), &["`environment:production` machines", "`environment:production` machines"])]
#[case::every_fault_of_one_environment(
    studio(production(["web"]).instances(databases().major(20)).daemons(daemon("sync", "sync").logs(Logs::new().max_files(1)))), &["`daemon:sync` logs", "`instance:main` major"]
)]
#[case::a_server_that_has_the_name_of_a_proxy_that_nobody_needs_yet(
    studio(production(["web"]).instances(instance(ResourceKind::Postgres, "reverse-proxy-web"))), &["`instance:reverse-proxy-web` <- `environment:production`"]
)]
#[case::a_parameter_of_the_environment_in_another_spelling(
    scheduling(production(["web"]).postgres("Cron.Database_Name", "other")), &["`environment:production` postgres.Cron.Database_Name"]
)]
#[case::a_parameter_of_the_instance_over_a_fitting_one(
    scheduling(production(["web"]).postgres("cron.database_name", "shop_db").instances(databases().settings("cron.database_name", "other"))), &["`instance:main`"]
)]
fn a_plan_refuses(#[case] declared: Backend, #[case] want: &[&str]) -> Result<(), Failure> {
    let refused = match Fleet::new(&declared)?.placed() {
        Err(PlanError::Refused(refused)) => refused.into_iter().collect_vec(),
        outcome => refusals(outcome)?.into_iter().filter_map(|conflict| if let PlacementConflict::Invalid(refusal) = conflict { Some(refusal) } else { None }).collect(),
    };
    let sites = refused.iter().map(|refusal| iter::once(&refusal.at).chain(&refusal.related).join(" <- ")).sorted_unstable();
    assert_eq!(sites.collect_vec(), want, "{refused:?}");
    Ok(())
}

#[rstest]
#[case::another_backend_grants({
    let object = |kind: &str| format!("other/production/app:web/{kind}:views@67e55044-10b1-426f-9247-bb680e5fe0c8");
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("fast", cache()).resources("files", bucket(Unnamed)).resources("login", kv());
    let bound = override_(&shop).resources("db", granted::database(object("database"))).resources("fast", granted::cache(object("cache")));
    studio(production(["web"]).overrides(bound.resources("files", granted::bucket(object("bucket"))).resources("login", granted::kv(object("kv"))))).apps(shop)
})]
#[case::nobody_can_run(studio(production(["web"])).apps(app("shop", node("shop")).resources("login", identity())))]
fn no_machine_holds_a_server_that(#[case] declared: Backend) -> Result<(), Failure> {
    let placement = Fleet::new(&declared)?.placed()?;
    assert_eq!((placement.allocations.iter().map(|held| &held.workload).collect_vec(), placement.refused.len()), (vec![&web("shop")], 0));
    Ok(())
}

// --- [MEMORY]

#[rstest]
#[case::alone(&["db"], None, |fleet: Fleet| fleet, &[32])]
#[case::beside_a_large_app(&["db"], Some("28GiB"), |fleet: Fleet| fleet, &[4])]
#[case::beside_another_server(&["db", "ledger"], Some("28GiB"), |fleet: Fleet| fleet, &[2, 2])]
#[case::beside_a_store_whose_app_left(
    &["db"], Some("28GiB"),
    |fleet: Fleet| fleet.keeping(left(), (hosting::ResourceKind::Kv, ServiceEngine::KeyValue(zirbana_valkey::Engine::Valkey)), "web").running(left(), on(&[("web", 1)])), &[3]
)]
#[case::beside_a_database_whose_app_left(
    &["db"], Some("28GiB"), |fleet: Fleet| fleet.keeping(left(), (hosting::ResourceKind::Postgres, ServiceEngine::Postgres), "web").running(left(), on(&[("web", 1)])), &[3]
)]
#[case::beside_a_database_whose_app_left_with_more_than_the_least(
    &["db"], Some("28GiB"),
    |fleet: Fleet| fleet.keeping(left(), (hosting::ResourceKind::Postgres, ServiceEngine::Postgres), "web").running(left(), on(&[("web", 1)])).limited(left(), "web", 2_048), &[2]
)]
#[case::once_the_server_runs_under_its_share(&["db"], Some("28GiB"), |fleet: Fleet| fleet.running(running_server(), on(&[("web", 1)])).limited(running_server(), "web", 4_096), &[4])]
#[case::beside_the_volume_of_a_server_that_is_gone(&["db"], Some("28GiB"), |fleet: Fleet| fleet.keeping(left(), (hosting::ResourceKind::Postgres, ServiceEngine::Postgres), "web"), &[4])]
#[case::beside_other_projects(&["db"], Some("28GiB"), |fleet: Fleet| fleet.each(|limits| limits.reserved_bytes = 1 << 30), &[3])]
#[case::beside_what_others_use_unannounced(&["db"], Some("28GiB"), |fleet: Fleet| fleet.each(|limits| limits.unreserved_bytes = 1 << 30), &[4])]
fn database_servers_share_the_memory_that_is_left(#[case] databases: &[&str], #[case] memory: Option<&str>, #[case] observed: fn(Fleet) -> Fleet, #[case] want: &[u64]) -> Result<(), Failure> {
    let process = memory.into_iter().fold(Process::new(), Process::memory);
    let shop = databases.iter().fold(program("shop", process), |shop, key| shop.resources(*key, postgres()));
    let fleet = Fleet::new(&studio(production(["web"])).apps(shop))?.each(|limits| limits.memory_bytes = Some(32 << 30));
    let (earlier, now) = (fleet.placed()?, observed(fleet));
    let budgets = [now.placed()?.memory, earlier.admit(None, &now.evidence)?].map(|memory| memory.values().flat_map(BTreeMap::values).map(|budget| budget.0.get() >> 30).collect_vec());
    assert_eq!(budgets, [want, want]);
    Ok(())
}

#[rstest]
#[case::has_no_room_beside_a_new_app(0, "900MiB", None)]
#[case::has_its_least_beside_a_smaller_one(0, "512MiB", Some(512))]
#[case::stays_beside_the_app_it_ran_with(1, "900MiB", Some(512))]
fn a_database_server(#[case] deployments: usize, #[case] memory: &str, #[case] want: Option<u64>) -> Result<(), Failure> {
    let shop = program("shop", Process::new().memory(memory)).resources("db", postgres());
    let fleet = (0..deployments).try_fold(Fleet::new(&studio(production(["web"])).apps(shop))?, |fleet, _| {
        let placement = fleet.placed()?;
        Ok::<_, Failure>(fleet.deployed(&placement))
    })?;
    let budget = match fleet.each(|limits| limits.memory_bytes = Some(1 << 30)).placed() {
        Err(PlanError::Conflicts(_)) => None,
        placement => placement?.memory.values().flat_map(BTreeMap::values).map(|budget| budget.0.get() >> 20).next(),
    };
    assert_eq!(budget, want);
    Ok(())
}

// --- [FAILURE_DOMAINS]

#[rstest]
#[case::each_in_a_place_of_its_own([Some("a"), Some("b"), Some("c")], 2, &[])]
#[case::two_in_one_place([Some("a"), Some("a"), Some("b")], 1, &[])]
#[case::two_in_one_place_that_both_have_to_answer([Some("a"), Some("a"), Some("b")], 2, &["north", "south"])]
#[case::all_in_one_place([Some("a"), Some("a"), Some("a")], 1, &["north", "south", "west"])]
#[case::one_whose_place_nobody_states([Some("a"), Some("b"), None], 1, &["west"])]
#[case::nothing_waits_for_another([None, None, None], 0, &[])]
fn a_server_is_exposed_where_the_loss_of_its_place_leaves_too_few(#[case] sites: [Option<&str>; 3], #[case] count: usize, #[case] want: &[&str]) -> Result<(), Failure> {
    let machines = ["north", "south", "west"];
    let domains = iter::zip(machines, sites).filter_map(|(machine, site)| Some((literal!(Name, machine), FailureDomain::Site(literal!(Name, site?))))).collect::<BTreeMap<_, _>>();
    let on = NEBTreeSet::try_from_set(machines.map(|machine| literal!(Id<Machine>, machine)).into()).ok_or(Failure::Missing("machines"))?;
    let exposed = Hosting::Machines { engine: ServiceEngine::Postgres, on }.exposed(count, |machine| domains.get(machine)).into_iter().map(|machine| machine.name().to_string()).collect_vec();
    assert_eq!(exposed, want);
    Ok(())
}
