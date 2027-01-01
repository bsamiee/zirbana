use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::{property_test, sample::Index};
use rstest::rstest;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Kind};
use zirbana_declarations::{Backend, ContainerRun, Process, ProcessRun, ResourceKind, Schedule, Unnamed, VolumeAccess};
use zirbana_declarations::{app, aws, backend, bucket, cache, container, daemon, instance, local, node, postgres, queue, receive, shared_filesystem, volume};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::Intent;
use zirbana_placement::selection::{Change, Role, Target};
use zirbana_placement::services::NativeNames;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::backends;
use zirbana_project_tests::document;
use zirbana_service_manager::supervision::Manager;

use crate::{Failure, Fleet, production, program, studio};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn on_this_computer(declared: &Backend) -> Result<Intent<()>, Failure> { Ok(Intent::local(&document(declared)?, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn sharing() -> Result<Fleet, Failure> {
    let api = program("api", Process::new().port(8_080)).resources("db", postgres());
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("sessions", cache()).resources("api", &api);
    let shop = shop.resources("media", bucket("media")).resources("mail", queue("mail"));
    let blog = app("blog", node("blog")).resources("media", bucket("media")).resources("mail", receive(queue("mail")));
    Fleet::new(&studio(production(["web"])).apps([api, blog, shop]))
}

fn standing(fleet: Fleet, apps: BTreeSet<Address>) -> Result<Fleet, PlanError> {
    let Some(chosen) = NEBTreeSet::try_from_set(apps) else { return Ok(fleet) };
    let placement = fleet.changed(Change { chosen: Some(chosen), .. })?;
    Ok(fleet.deployed(&placement))
}

fn addresses(texts: &[&str]) -> Result<BTreeSet<Address>, Failure> { Ok(texts.iter().map(|text| text.parse()).collect::<Result<_, _>>()?) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[rstest]
#[case::an_app_and_what_does_not_run_yet(&["app:blog"], "app:shop", &["app:api", "app:shop", "instance:cache-app-shop-sessions", "instance:main-app-api-db", "instance:main-app-shop-db"], &[])]
#[case::an_app_without_what_others_use(&["app:api", "app:blog", "app:shop"], "app:shop", &["app:shop", "instance:cache-app-shop-sessions", "instance:main-app-shop-db"], &[])]
#[case::an_app_that_another_calls(&["app:api", "app:blog", "app:shop"], "app:api", &["app:api", "instance:main-app-api-db"], &["app:shop"])]
#[case::an_app_that_another_sends_to(&["app:api", "app:blog", "app:shop"], "app:blog", &["app:blog", "instance:main-app-blog-mail"], &["app:shop"])]
#[case::a_process_of_a_running_app_alone(&["app:api", "app:blog", "app:shop"], "app:shop/process:web", &[], &[])]
#[case::the_whole_app_of_a_process_that_does_not_run(
    &["app:api", "app:blog"], "app:shop/process:web", &["app:shop", "instance:cache-app-shop-sessions", "instance:main-app-shop-db"], &[]
)]
#[case::a_bucket_with_its_server_and_proxy(
    &["app:api", "app:blog", "app:shop"], "bucket:media", &["instance:bucket-shared-media", "instance:reverse-proxy-web"], &["app:blog", "app:shop"]
)]
#[case::a_server(&["app:api", "app:blog", "app:shop"], "instance:main-app-shop-db", &["instance:main-app-shop-db"], &["app:shop"])]
fn a_change_includes(#[case] running: &[&str], #[case] chosen: Address, #[case] included: &[&str], #[case] affected: &[&str]) -> Result<(), Failure> {
    let selection = standing(sharing()?, addresses(running)?)?.applied(chosen)?.selection;
    let of = |role| selection.0.iter().filter(move |(address, member)| member.role == role && matches!(address.kind(), Kind::App | Kind::Instance)).map(|(address, _)| address.clone());
    assert_eq!([Role::Included, Role::Affected].map(|role| of(role).collect::<BTreeSet<_>>()), [addresses(included)?, addresses(affected)?], "{selection}");
    Ok(())
}

#[test]
fn an_app_that_only_shares_a_proxy_with_the_change_is_not_affected() -> Result<(), Failure> {
    let apps = ["blog", "shop"].map(|name| app(name, node(name)).resources("files", bucket(Unnamed)));
    let fleet = standing(Fleet::new(&studio(production(["web"])).apps(apps))?, addresses(&["app:blog", "app:shop"])?)?;
    let selection = fleet.applied("app:shop".parse()?)?.selection;
    let [proxy, blog] = ["instance:reverse-proxy-web", "app:blog"].try_map(str::parse::<Address>)?;
    assert_eq!([proxy, blog].map(|address| selection.role(&address)), [Some(Role::Included), None], "{selection}");
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_supplies_what_it_needs_and_leaves_all_others_in_place(#[strategy = backends()] backend: zirbana_placement_tests::Backend, running: [bool; 4], chosen: Index) {
    let fleet = Fleet::from(backend);
    let apps = fleet.document.apps.iter().map(|app| Address::from(&app.id)).collect_vec();
    let running = iter::zip(&apps, running).filter(|(_, runs)| *runs).map(|(app, _)| app.clone()).collect::<BTreeSet<_>>();
    let fleet = standing(fleet, running.clone())?;
    let chosen = chosen.get(&apps);
    let placement = fleet.applied(chosen.clone())?;
    let unlisted = running.iter().fold(fleet.clone(), Fleet::unlisted).applied(chosen.clone())?;
    prop_assert_eq!(&unlisted.selection, &placement.selection, "without a list of what the running apps own");
    let before = fleet.evidence.workloads.iter().filter_map(|(workload, known)| Some((workload.clone(), known.running.clone()?))).collect::<BTreeMap<_, _>>();
    let stood = |address: &Address| before.iter().any(|(workload, on)| if on.0.is_empty() { workload == address } else { address.contains(workload) });
    prop_assert_eq!(&placement.refused, &BTreeMap::new());

    let needed = placement.dependencies.links().iter().filter(|link| placement.selection.includes(&link.from) && !matches!(link.relation, Relation::RunsOn | Relation::Serves));
    let missing = needed.map(|link| &link.to).filter(|address| !stood(address) && !placement.selection.includes(address)).collect_vec();
    prop_assert_eq!(missing, Vec::<&Address>::new(), "for {}\n{}", chosen, placement.selection);

    let restarted = placement.selection.0.keys().filter(|address| address.kind() == Kind::Process && placement.selection.includes(address) && stood(address) && !chosen.contains(address));
    prop_assert_eq!(restarted.collect_vec(), Vec::<&Address>::new(), "for {}\n{}", chosen, placement.selection);

    let placed = grouped::<_, _, Assignment>(placement.allocations.iter().map(|held| (held.workload.clone(), [(held.machine.clone(), held.copies)])));
    let before = before.into_iter().filter(|(_, on)| on.copies() > 0).collect();
    let [left, before] = [placed, before].map(|mut workloads| {
        workloads.retain(|workload, _| !placement.selection.includes(workload));
        workloads
    });
    prop_assert_eq!(left, before, "beside {}", chosen);
}

#[rstest]
#[case::an_app_without_its_data(&["app:shop"], Ok(&[
    "app:api/process:web", "app:blog/process:web", "instance:bucket-shared-media", "instance:main-app-api-db", "instance:main-app-blog-mail", "instance:main-app-shop-db",
    "instance:reverse-proxy-web"
][..]))]
#[case::an_app_with_a_database_named_beside_it(&["app:shop", "app:shop/database:db"], Ok(&[
    "app:api/process:web", "app:blog/process:web", "instance:bucket-shared-media", "instance:main-app-api-db", "instance:main-app-blog-mail", "instance:reverse-proxy-web"
][..]))]
#[case::no_app_that_another_calls(&["app:api"], Err("app:shop"))]
#[case::no_app_that_another_sends_to(&["app:blog"], Err("app:shop/database:db"))]
fn a_removal_takes(#[case] chosen: &[&str], #[case] want: Result<&[&str], &str>) -> Result<(), Failure> {
    let fleet = standing(sharing()?, addresses(&["app:api", "app:blog", "app:shop"])?)?;
    let removed = match fleet.changed(Change { chosen: NEBTreeSet::try_from_set(addresses(chosen)?), removed: true }) {
        Err(PlanError::Conflicts(conflicts)) => Err(conflicts.into_iter().filter_map(|conflict| if let PlacementConflict::Stranded(link) = conflict { Some(link.from) } else { None }).collect()),
        removed => Ok(removed?.allocations.into_iter().map(|held| held.workload).collect()),
    };
    let want = match want {
        Ok(left) => Ok(addresses(left)?),
        Err(user) => Err(addresses(&[user])?),
    };
    assert_eq!(removed, want);
    Ok(())
}

#[test]
fn an_app_leaves_the_shared_filesystem_of_its_volume_behind() -> Result<(), Failure> {
    let media = shared_filesystem("media", aws::efs("eu-central-1").subnets("subnet-1"));
    let files = volume("files").storage(&media).access(VolumeAccess::shared());
    let shop = program("shop", Process::new().mounts("/media", &files));
    let fleet = Fleet::new(&studio(production(["web"]).shared_filesystems(&media).volumes(files)).apps(&shop))?;
    let dependencies = Intent::named(&fleet.view(), &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
    let selection = dependencies.select(&Change { chosen: NEBTreeSet::try_from_set(addresses(&["app:shop"])?), removed: true }, &fleet.evidence)?;
    let [shop, media] = [shop.address(), media.address()].try_map(|address| address.parse::<Address>())?;
    assert_eq!([shop, media].map(|address| selection.role(&address)), [Some(Role::Included), None], "{selection}");
    Ok(())
}

#[rstest]
#[case::nothing(Some(&[][..]), &[])]
#[case::the_queue(Some(&["mail"][..]), &["queue:mail"])]
#[case::nobody_knows_what(None, &["queue:mail"])]
fn a_database_outside_the_change_keeps_the_messages_it_holds(#[case] held: Option<&[&str]>, #[case] forwarded: &[&str]) -> Result<(), Failure> {
    let api = app("api", node("api")).resources("db", postgres());
    let blog = app("blog", node("blog")).resources("mail", receive(queue("mail")));
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("mail", queue("mail"));
    let primary = instance(ResourceKind::Postgres, "primary").serves([&api, &shop]);
    let database = "app:shop/database:db".parse::<Address>()?;
    let fleet = standing(Fleet::new(&studio(production(["box"]).instances(primary)).apps([api, blog, shop]))?, addresses(&["app:shop"])?)?;
    let fleet = held.into_iter().fold(fleet, |fleet, held| fleet.holding(database.clone(), held));
    let placement = fleet.applied("app:api".parse()?)?;
    let shares = placement.resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| share.owner == database);
    assert_eq!(shares.flat_map(|share| share.kind.messages()).map(|message| message.name.clone()).collect::<BTreeSet<_>>(), addresses(forwarded)?);
    Ok(())
}

// --- [TARGETS]

#[rstest]
#[case::app(
    Target::Component, "app:shop", &["app:api/process:web", "app:shop/process:migrate", "app:shop/process:web", "app:shop/process:worker", "container:search"],
    &["instance:main-app-api-db", "instance:main-app-shop-db"]
)]
#[case::process(
    Target::Component, "app:shop/process:web", &["app:api/process:web", "app:shop/process:migrate", "app:shop/process:web"], &["instance:main-app-api-db", "instance:main-app-shop-db"]
)]
#[case::called_process(Target::Component, "app:api/process:web", &["app:api/process:web"], &["instance:main-app-api-db"])]
#[case::database(Target::Component, "app:shop/database:db", &[], &["instance:main-app-shop-db"])]
#[case::command_beside_an_app(Target::Command, "app:shop", &[], &["instance:main-app-shop-db"])]
#[case::command_in_place_of_a_process(Target::Command, "app:shop/process:worker", &[], &["instance:main-app-shop-db"])]
fn a_target_brings_what_it_needs_to_run(#[case] target: fn(Address) -> Target, #[case] address: Address, #[case] programs: &[&str], #[case] servers: &[&str]) -> Result<(), Failure> {
    let [api, blog] = [("api", 8_080), ("blog", 8_081)].map(|(name, port)| program(name, Process::new().port(port)).resources("db", postgres()));
    let (search, mail) = (container("search", "busybox:1.37.0").port(7_700), container("mail", "busybox:1.37.0"));
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("api", &api).processes("migrate", Process::new().run(ProcessRun::release()));
    let worker = Process::new().after(shop.select("web")).env("SEARCH", search.host());
    let shop = shop.processes("web", Process::new().env("BLOG", blog.select("web").public_url())).processes("worker", worker);
    let whole = on_this_computer(&backend("studio").apps([shop, api, blog]).local(local().containers([search, mail])))?;
    let selected = whole.select(&BTreeSet::from([target(address)]))?;
    let (served, running): (BTreeSet<_>, BTreeSet<_>) = selected.places().map(|(workload, _)| workload).partition(|workload| workload.kind() == Kind::Instance);
    let linked = selected.dependencies.links().iter().flat_map(|link| [&link.from, &link.to]).filter(|end| matches!(end.kind(), Kind::Process | Kind::Container));
    assert_eq!((&running, &served), (&addresses(programs)?, &addresses(servers)?));
    assert_eq!(&linked.cloned().collect::<BTreeSet<_>>() - &running, BTreeSet::new(), "programs outside the selection that its order names");
    Ok(())
}

#[test]
fn a_local_daemon_waits_for_the_container_whose_port_it_is_given() -> Result<(), Failure> {
    let search = container("search", "busybox:1.37.0").port(7_700);
    let daemons = [daemon("sync", "sync").env("SEARCH", search.url()), daemon("open", "open").env("PAGE", search.public_url())];
    let dependencies = on_this_computer(&backend("studio").local(local().containers(&search).daemons(daemons)))?.dependencies;
    let awaited = ["daemon:sync", "daemon:open"].try_map(|daemon| daemon.parse::<Address>().map(|daemon| dependencies.awaited(&daemon).cloned().collect_vec()))?;
    assert_eq!(awaited, [vec![search.address().parse()?], vec![search.address().parse()?]]);
    Ok(())
}

#[test]
fn a_command_names_what_every_process_of_its_app_reads() -> Result<(), Failure> {
    let (search, blog) = (container("search", "busybox:1.37.0").port(7_700), program("blog", Process::new().port(8_081)));
    let shop = app("shop", node("shop")).env("SEARCH", search.url()).processes("web", Process::new().env("BLOG", blog.select("web").public_url()));
    let dependencies = on_this_computer(&backend("studio").apps([shop, blog]).local(local().containers(search)))?.dependencies;
    let named = ["app:shop", "app:shop/process:web"].try_map(|program| program.parse::<Address>().map(|program| dependencies.references(&program).cloned().collect::<BTreeSet<_>>()))?;
    assert_eq!(named, [addresses(&["container:search"])?, addresses(&["app:blog/process:web", "container:search"])?]);
    Ok(())
}

#[test]
fn an_intent_names_what_runs_on_a_schedule_or_on_request() -> Result<(), Failure> {
    let nightly = || Schedule::new("0 2 * * *");
    let shop = app("shop", node("shop")).processes("web", Process::new()).processes("migrate", Process::new().run(ProcessRun::release()));
    let shop = shop.processes("export", Process::new().run(ProcessRun::manual())).processes("report", Process::new().run(ProcessRun::schedule(nightly())));
    let containers = [container("batch", "busybox:1.37.0").run(ContainerRun::Manual), container("search", "busybox:1.37.0")];
    let here = local().containers(containers).daemons([daemon("agent", "agent"), daemon("sync", "sync").schedule(nightly())]);
    let intent = on_this_computer(&backend("studio").local(here).apps(shop))?;
    assert_eq!(intent.deferred().collect::<BTreeSet<_>>(), addresses(&["app:shop/process:export", "app:shop/process:report", "container:batch", "daemon:sync"])?);
    Ok(())
}
