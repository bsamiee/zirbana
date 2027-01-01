use core::iter;

use itertools::Itertools;
use proptest::collection::btree_map;
use proptest::prelude::{ProptestConfig, Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use zirbana::hosting::{self, ServiceKind};
use zirbana::reference::{Address, Renames};
use zirbana_declarations::{App, AppResourcesValue, Backend, Binding, Instance, ResourceKind, Unnamed};
use zirbana_declarations::{app, aws, backend, bucket, cache, instance, local, node, override_, postgres, queue, receive, stream};
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{NativeNames, Share};
use zirbana_placement_tests::backends;
use zirbana_project_tests::{assert_refused, decode, document};
use zirbana_service_manager::supervision::Manager;

use crate::{Failure, Fleet, production, studio};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded(intent: &Intent, renames: &Renames) -> NativeNames {
    let instances = &intent.resources.instances;
    let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    let declared = instances.iter().filter_map(|instance| Some((Address::from(instance.declared.as_ref()?), instance.name.clone())));
    let servers = shares.clone().map(|(instance, share)| (share.owner.clone(), instance.name.clone())).chain(declared);
    let logins = shares.clone().flat_map(|(_, share)| iter::chain([(&share.owner, &share.native_name)], share.kind.senders().map(|(owner, sender)| (owner, &sender.role))));
    let messages = shares.flat_map(|(_, share)| share.kind.messages()).map(|message| (&message.name, &message.native_name));
    NativeNames {
        instances: servers.map(|(owner, name)| (renames.current(&owner), name)).collect(),
        resources: logins.chain(messages).map(|(owner, name)| (renames.current(owner), name.clone())).collect(),
        ..NativeNames::default()
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn requesting(name: &str, key: &str, request: impl Into<AppResourcesValue>) -> App { app(name, node(name)).resources(key, request) }
fn shared(kind: ResourceKind) -> Instance { instance(kind, "shared") }

fn bound(kind: ResourceKind, request: fn() -> AppResourcesValue, bindings: [Binding; 2]) -> Backend {
    let apps = ["blog", "shop"].map(|name| requesting(name, "it", request()));
    let bindings = iter::zip(&apps, bindings).map(|(app, binding)| override_(app).resources("it", binding));
    studio(production(["web"]).instances(shared(kind)).overrides(bindings)).apps(&apps)
}

fn uploading(name: &str, key: &str) -> Backend { studio(production(["web"]).hosted(aws::object_storage("eu-west-1"))).apps(requesting(name, key, bucket(Unnamed))) }

fn drawn() -> impl Strategy<Value = Backend> {
    let keys = select(vec!["db", "api_db", "db_owner"]);
    let requests = select(vec![AppResourcesValue::from(postgres()), postgres().into(), stream().into(), bucket(Unnamed).into(), cache().into()]);
    let requested = || btree_map(keys.clone(), requests.clone(), 1..=3);
    (requested(), requested(), option::of(select(vec![ResourceKind::Postgres, ResourceKind::Bucket]))).prop_map(|(shop, api, kind)| {
        let apps = [("shop", shop), ("shop-api", api)].map(|(name, requests)| requests.into_iter().fold(app(name, node(name)), |app, (key, request)| app.resources(key, request)));
        backend("studio").apps(apps).local(local().instances(kind.map(shared)))
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn no_two_requests_share_a_login_or_a_container(#[strategy = drawn()] declared: Backend) {
    let Ok(document) = document(&declared) else { return Ok(()) };
    let Ok(intent) = Intent::local(&document, Manager::LOCAL, &NativeNames::default()) else { return Ok(()) };
    let names = intent.resources.instances.iter().flat_map(|instance| {
        let pooler = (instance.category == ServiceKind::Resource(hosting::ResourceKind::Postgres)).then(|| format!("{}-pgbouncer", instance.name));
        let containers = iter::chain([instance.name.to_string()], pooler).map(|name| ("a container".to_owned(), name));
        containers.chain(instance.shares.iter().flat_map(Share::logins).map(move |(_, login)| (instance.name.to_string(), login.into_owned())))
    });
    prop_assert_eq!(names.duplicates().collect_vec(), Vec::<(String, String)>::new());
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_renamed_app_keeps_every_name_it_was_deployed_with(#[strategy = backends()] backend: zirbana_placement_tests::Backend) {
    let renamed = serde_json::to_string(&backend.document)?.replace("\"app:api", "\"app:store").replace(r#""id":"app:store""#, r#""id":"app:store","aliases":["app:api"]"#);
    let document = decode(&renamed)?;
    let environment = document.environments.first().cloned().ok_or(Failure::Missing("environment"))?;
    let (before, after) = (Fleet::from(backend), Fleet::from(zirbana_placement_tests::Backend { environment, document }));
    let renames = after.view().renames();
    let names = recorded(&Intent::named(&before.view(), &NativeNames::default()).map_err(PlanError::Refused)?, &renames);
    prop_assert_eq!(recorded(&Intent::named(&after.view(), &names).map_err(PlanError::Refused)?, &renames), names);
}

#[rstest]
#[case::the_roles_of_a_database(47, |length| (requesting("portfolio", &"d".repeat(length), postgres()), format!("app:portfolio/database:{}", "d".repeat(length))))]
#[case::a_bucket_as_a_label_of_dns(53, |length| (requesting("portfolio", &"f".repeat(length), bucket(Unnamed)), format!("app:portfolio/bucket:{}", "f".repeat(length))))]
#[case::the_login_of_a_sender_at_its_receiver(55, |length| (requesting(&"m".repeat(length), "uploads", queue("uploads")), format!("app:{}/queue:uploads", "m".repeat(length))))]
fn a_derived_name_fits(#[case] longest: usize, #[case] declared: fn(usize) -> (App, String)) -> Result<(), Failure> {
    let outcome =
        |app: App| Ok::<_, Failure>(Intent::named(&Fleet::new(&studio(production(["web"])).apps([app, requesting("desk", "uploads", receive(queue("uploads")))]))?.view(), &NativeNames::default()));
    let (long, address) = declared(longest + 1);
    assert_refused(outcome(declared(longest).0)?, &[], &format!("a name of {longest}"));
    assert_refused(outcome(long)?, &[&format!("`{address}`")], &format!("a name one past {longest}"));
    Ok(())
}

#[rstest]
#[case::servers_whose_names_fold_into_one(
    studio(production(["web"])).apps([requesting("shop", "api_db", cache()), requesting("shop-api", "db", cache())]), &["`app:shop-api/cache:db` <- `app:shop/cache:api_db`"]
)]
#[case::a_server_with_the_name_of_a_pooler(
    studio(production(["web"]).instances([instance(ResourceKind::Postgres, "ledger"), instance(ResourceKind::Cache, "ledger-pgbouncer")])),
    &["`instance:ledger-pgbouncer` <- `instance:ledger`"]
)]
#[case::no_pooler_of_a_supplier(
    studio(production(["web"]).instances([
        instance(ResourceKind::Postgres, "ledger").hosted(aws::rds("eu-west-1", "db.t4g.medium")), instance(ResourceKind::Cache, "ledger-pgbouncer")
    ])),
    &[]
)]
#[case::no_schema_owner_at_another_server(studio(production(["web"])).apps(requesting("shop", "db", postgres()).resources("db_owner", postgres())), &[])]
#[case::a_schema_owner_at_the_same_server(
    studio(production(["web"]).instances(shared(ResourceKind::Postgres))).apps(requesting("shop", "db", postgres()).resources("db_owner", postgres())),
    &["`app:shop/database:db_owner` <- `app:shop/database:db`"]
)]
#[case::no_logins_for_one_existing_database(bound(ResourceKind::Postgres, || postgres().into(), [Binding::existing("ledger"), Binding::existing("ledger")]), &[])]
#[case::an_adopted_database_with_the_name_of_a_login(
    bound(ResourceKind::Postgres, || postgres().into(), [Binding::existing("ledger"), Binding::adopt("blog_it")]), &["`app:shop/database:it` <- `app:blog/database:it`"]
)]
#[case::no_adopted_database_that_its_former_app_still_uses(bound(ResourceKind::Postgres, || postgres().into(), [Binding::existing("blog_it"), Binding::adopt("blog_it")]), &[])]
#[case::a_bucket_that_two_apps_adopt(
    bound(ResourceKind::Bucket, || bucket(Unnamed).into(), [Binding::adopt("media"), Binding::adopt("media")]), &["`app:shop/bucket:it` <- `app:blog/bucket:it`"]
)]
#[case::no_bucket_that_one_adopts_and_another_uses(bound(ResourceKind::Bucket, || bucket(Unnamed).into(), [Binding::adopt("media"), Binding::existing("media")]), &[])]
#[case::a_database_that_the_pooler_answers_for_itself(
    bound(ResourceKind::Postgres, || postgres().into(), [Binding::existing("ledger"), Binding::existing("pgbouncer")]), &["`app:shop/database:it`"]
)]
#[case::no_database_whose_name_every_client_decodes(bound(ResourceKind::Postgres, || postgres().into(), [Binding::existing("ledger"), Binding::existing("50% é b")]), &[])]
#[case::no_long_name_that_no_server_reads(studio(production(["web"])).apps(requesting("shop", &"c".repeat(90), cache()).resources("db", postgres()).resources("q".repeat(90), queue(Unnamed))), &[])]
#[case::a_bucket_of_two_letters(studio(production(["web"])).apps(requesting("shop", "files", bucket("cv"))), &["`bucket:cv`"])]
#[case::a_bucket_that_ends_as_an_access_point(uploading("shop", "S3Alias"), &["`app:shop/bucket:S3Alias`"])]
#[case::a_bucket_that_starts_as_one_of_amazon(uploading("sthree", "assets"), &["`app:sthree/bucket:assets`"])]
#[case::no_bucket_beside_the_reserved_names(uploading("sthreefold", "S3AliasData"), &[])]
fn a_plan_refuses_the_names_of(#[case] declared: Backend, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(Intent::named(&Fleet::new(&declared)?.view(), &NativeNames::default()), want, "");
    Ok(())
}

#[rstest]
#[case::from_the_first_day(NativeNames::default())]
#[case::after_it_owned_the_bucket(NativeNames { resources: [("app:shop/bucket:files".parse()?, "media".to_owned())].into(), ..NativeNames::default() })]
fn an_app_signs_in_under_its_own_name_to_a_bucket_that_is_not_its_own(#[case] native: NativeNames) -> Result<(), Failure> {
    let shop = requesting("shop", "files", bucket(Unnamed));
    let fleet = Fleet::new(&studio(production(["web"]).overrides(override_(&shop).resources("files", Binding::existing("media")))).apps(shop))?;
    let intent = Intent::named(&fleet.view(), &native).map_err(PlanError::Refused)?;
    let shares = intent.resources.instances.iter().flat_map(|instance| &instance.shares).map(|share| (share.native_name.as_str(), share.object()));
    assert_eq!(shares.collect_vec(), [("shop-files", "media")]);
    Ok(())
}

#[test]
fn recovery_finds_every_declared_reader_of_the_same_object_on_the_same_server() -> Result<(), Failure> {
    let [shop, api] = ["shop", "api"].map(|name| requesting(name, "db", postgres()).resources("files", bucket(Unnamed)));
    let [desk, blog, archive] = ["desk", "blog", "archive"].map(|name| requesting(name, "db", postgres()));
    let instances = [instance(ResourceKind::Postgres, "main"), instance(ResourceKind::Postgres, "old").serves(&archive), instance(ResourceKind::Bucket, "files")];
    let overrides = [
        override_(&shop).resources("db", Binding::adopt("ledger")).resources("files", Binding::adopt("media")),
        override_(&api).resources("db", Binding::existing("ledger")).resources("files", Binding::existing("media")),
        override_(&desk).resources("db", Binding::existing("ledger")),
        override_(&blog).resources("db", Binding::existing("posts")),
        override_(&archive).resources("db", Binding::existing("ledger")),
    ];
    let fleet = Fleet::new(&studio(production(["web"]).instances(instances).overrides(overrides)).apps([shop, api, desk, blog, archive]))?;
    let dependencies = Intent::named(&fleet.view(), &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
    let readers = dependencies.readers().map(|(owner, reader)| (owner.to_string(), reader.to_string())).sorted_unstable().collect_vec();
    let want = [("app:shop/bucket:files", "app:api/bucket:files"), ("app:shop/database:db", "app:api/database:db"), ("app:shop/database:db", "app:desk/database:db")];
    assert_eq!(readers, want.map(|(owner, reader)| (owner.to_owned(), reader.to_owned())));
    Ok(())
}
