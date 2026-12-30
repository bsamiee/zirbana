use std::collections::BTreeSet;

use itertools::Itertools;
use proptest::collection::btree_map;
use proptest::prelude::{ProptestConfig, Strategy, prop_assert_eq};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::Address;
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Intent, placed};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_placement_tests::{Backend, backends};
use zirbana_project_tests::{assert_refused, checked, decode};
use zirbana_service_manager::supervision::Manager;

use crate::{DB, Failure, app, planned, production, target};

// --- [VALUES] --------------------------------------------------------------------------

const FILES: &str = r#""files":{"bucket":{}}"#;

const S3: &str = r#","hosted":[{"aws.objectStorage":{"region":"eu-west-1"}}]"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn resource_names() -> impl Strategy<Value = String> {
    let keys = select(["db", "api_db", "db_owner"].map(str::to_owned).into_iter().chain([48, 49].map(|length| "k".repeat(length))).collect::<Vec<_>>());
    let stated = select(vec![r#"{"postgres":{}}"#, r#"{"postgres":{}}"#, r#"{"stream":{}}"#, r#"{"bucket":{}}"#, r#"{"cache":{}}"#]);
    let drawn = || btree_map(keys.clone(), stated.clone(), 1..=3);
    (drawn(), drawn(), option::of(select(vec!["postgres", "bucket"]))).prop_map(|(shop, api, shared)| {
        let members = [("shop", shop), ("shop-api", api)].map(|(name, requests)| app(name, &requests.iter().map(|(key, request)| format!(r#""{key}":{request}"#)).join(",")));
        let instances = shared.map_or_default(|service| format!(r#"{{"service":"{service}","id":"instance:shared"}}"#));
        format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}],"local":{{"instances":[{instances}]}}}}"#, members.join(","))
    })
}

pub(super) fn recorded_names<P>(instances: &[Instance<P>], current: impl Fn(&Address) -> Address) -> NativeNames {
    let shares = || instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    let messages = shares().flat_map(|(_, share)| share.kind.messages()).map(|message| (current(&message.name), message.native_name.clone()));
    let senders = shares().flat_map(|(_, share)| share.kind.senders()).map(|(owner, sender)| (current(owner), sender.role.clone()));
    let held = shares().map(|(instance, share)| (current(&share.owner), instance.name.clone()));
    let declared = instances.iter().filter_map(|instance| Some((current(&Address::from(instance.declared.as_ref()?)), instance.name.clone())));
    let resources = shares().map(|(_, share)| (current(&share.owner), share.native_name.clone())).chain(messages).chain(senders).collect();
    NativeNames { instances: held.chain(declared).collect(), resources, ..NativeNames::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn native_names_are_unique_and_within_length_limits(#[strategy = resource_names()] definition: String) {
    let Ok(document) = checked(&definition)? else { return Ok(()) };
    let Ok(intent) = Intent::local(&document, Manager::LOCAL, &NativeNames::default()) else { return Ok(()) };
    let instances = intent.resources.instances.iter();
    let containers =
        instances.clone().flat_map(|instance| [Some(instance.name.to_string()), (instance.category == ServiceKind::Resource(ResourceKind::Postgres)).then(|| format!("{}-pgbouncer", instance.name))]);
    let containers = containers.flatten().map(|name| ("a container".to_owned(), name, 1..=63));
    let stored = instances.flat_map(|instance| {
        let (suffixes, limit) = match instance.category {
            ServiceKind::Resource(ResourceKind::Postgres) => (&["", "_owner", "_mover", "_read"][..], 1..=63),
            ServiceKind::Resource(ResourceKind::Bucket) => (&[""][..], 3..=63),
            _ => (&[""][..], 1..=usize::MAX),
        };
        instance.shares.iter().cartesian_product(suffixes).map(move |(share, suffix)| (instance.name.to_string(), format!("{}{suffix}", share.native_name), limit.clone()))
    });
    let claims = containers.chain(stored).collect::<Vec<_>>();
    let refused = claims.iter().filter(|(_, name, limit)| !limit.contains(&name.len())).collect::<Vec<_>>();
    let shared = claims.iter().map(|(reader, name, _)| (reader, name)).duplicates().collect::<Vec<_>>();
    prop_assert_eq!((refused, shared), (Vec::new(), Vec::new()));
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn app_renames_preserve_recorded_names(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let before = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    let renamed = serde_json::to_string(document)?.replace("\"app:api", "\"app:store");
    let renamed = renamed.replace(r#""id":"app:store""#, r#""id":"app:store","aliases":["app:api"]"#);
    let renamed = decode(&renamed)?;
    let scope = target(&renamed)?;
    let renames = renamed.renames(Some(scope));
    let recorded = recorded_names(&before.resources.instances, |owner| renames.current(owner));
    let after = placed(&renamed, scope, &recorded).map_err(PlanError::Refused)?;
    prop_assert_eq!(recorded_names(&after.resources.instances, Address::clone), recorded);
}

#[rstest]
#[case::roles_of_a_database(47, |length| (app("portfolio", &format!(r#""{}":{{"postgres":{{}}}}"#, "d".repeat(length))), format!("`app:portfolio/database:{}`", "d".repeat(length))))]
#[case::a_bucket_as_a_dns_label(53, |length| (app("portfolio", &format!(r#""{}":{{"bucket":{{}}}}"#, "f".repeat(length))), format!("`app:portfolio/bucket:{}`", "f".repeat(length))))]
#[case::login_of_a_sender_at_its_receiver(55, |length| (app(&"m".repeat(length), r#""uploads":{"queue":{"name":"uploads"}}"#), format!("`app:{}/queue:uploads`", "m".repeat(length))))]
fn derived_names_respect_provider_length_limits(#[case] longest: usize, #[case] stated: fn(usize) -> (String, String)) -> Result<(), Failure> {
    let receiver = app("desk", r#""uploads":{"receive":{"queue":{"name":"uploads"}}}"#);
    let refused = |length| planned(&production(&[stated(length).0, receiver.clone()], ""));
    assert_refused(refused(longest)?, &[], &format!("a name of {longest}"));
    assert_refused(refused(longest + 1)?, &[&stated(longest + 1).1], &format!("a name one past {longest}"));
    Ok(())
}

#[rstest]
#[case::servers_after_folding_separators(&[app("shop", r#""api_db":{"cache":{}}"#), app("shop-api", r#""db":{"cache":{}}"#)], "", &["`app:shop-api/cache:db` <- `app:shop/cache:api_db`"])]
#[case::a_pooler_and_a_server(&[], r#","instances":[{"service":"postgres","id":"instance:ledger"},{"service":"cache","id":"instance:ledger-pgbouncer"}]"#,
    &["`instance:ledger-pgbouncer` <- `instance:ledger`"])]
#[case::a_pooler_of_a_supplier(
    &[],
    r#","instances":[{"service":"postgres","id":"instance:ledger","hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}},{"service":"cache","id":"instance:ledger-pgbouncer"}]"#,
    &[]
)]
#[case::a_schema_owner_and_a_database_of_another_server(&[app("shop", r#""db":{"postgres":{}},"db_owner":{"postgres":{}}"#)], "", &[])]
#[case::two_logins_for_one_existing_database(
    &[app("blog", DB), app("shop", DB)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"db":{"existing":"ledger"}}},{"app":"app:shop",
        "resources":{"db":{"existing":"ledger"}}}]"#,
    &[]
)]
#[case::a_schema_owner_and_a_database_of_one_server(
    &[app("shop", r#""db":{"postgres":{}},"db_owner":{"postgres":{}}"#)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}]"#,
    &["`app:shop/database:db_owner` <- `app:shop/database:db`"]
)]
#[case::a_login_and_an_adopted_database_of_its_name(
    &[app("blog", DB), app("shop", DB)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"db":{"existing":"ledger"}}},{"app":"app:shop",
        "resources":{"db":{"adopt":"blog_db"}}}]"#,
    &["`app:shop/database:db` <- `app:blog/database:db`"]
)]
#[case::a_database_whose_former_app_still_uses_it(
    &[app("blog", DB), app("shop", DB)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"db":{"existing":"blog_db"}}},{"app":"app:shop",
        "resources":{"db":{"adopt":"blog_db"}}}]"#,
    &[]
)]
#[case::a_bucket_two_apps_adopt(
    &[app("blog", FILES), app("shop", FILES)],
    r#","instances":[{"service":"bucket","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"files":{"adopt":"media"}}},{"app":"app:shop",
        "resources":{"files":{"adopt":"media"}}}]"#,
    &["`app:shop/bucket:files` <- `app:blog/bucket:files`"]
)]
#[case::a_bucket_one_app_adopts_and_another_uses(
    &[app("blog", FILES), app("shop", FILES)],
    r#","instances":[{"service":"bucket","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"files":{"adopt":"media"}}},{"app":"app:shop",
        "resources":{"files":{"existing":"media"}}}]"#,
    &[]
)]
#[case::a_database_whose_name_the_pooler_answers_itself(&[app("shop", DB)], r#","overrides":[{"app":"app:shop","resources":{"db":{"existing":"pgbouncer"}}}]"#, &["`app:shop/database:db`"])]
#[case::a_database_whose_name_every_client_decodes(&[app("shop", DB)], r#","overrides":[{"app":"app:shop","resources":{"db":{"existing":"50% é b"}}}]"#, &[])]
#[case::long_names_no_server_reads(&[app("shop", &format!(r#""db":{{"postgres":{{}}}},"{}":{{"cache":{{}}}},"{}":{{"queue":{{}}}}"#, "c".repeat(90), "q".repeat(90)))], "", &[])]
#[case::a_bucket_of_two_letters(&[app("shop", r#""files":{"bucket":{"name":"cv"}}"#)], "", &["`bucket:cv`"])]
#[case::a_bucket_ending_as_an_access_point(&[app("shop", r#""S3Alias":{"bucket":{}}"#)], S3, &["`app:shop/bucket:S3Alias`"])]
#[case::a_bucket_starting_as_amazons_own(&[app("sthree", r#""assets":{"bucket":{}}"#)], S3, &["`app:sthree/bucket:assets`"])]
#[case::a_bucket_beside_amazons_reserved_names(&[app("sthreefold", r#""S3AliasData":{"bucket":{}}"#)], S3, &[])]
fn name_conflicts_and_reserved_words_follow_provider_rules(#[case] apps: &[String], #[case] fields: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let text = production(apps, fields);
    assert_refused(planned(&text)?, want, &text);
    Ok(())
}

#[test]
fn an_app_that_gives_up_its_bucket_signs_in_under_its_own_name_from_then_on() -> Result<(), Failure> {
    let overrides = r#","overrides":[{"app":"app:shop","resources":{"files":{"existing":"media"}}}]"#;
    let document = decode(&production(&[app("shop", FILES)], overrides))?;
    let owner = "app:shop/bucket:files".parse::<Address>()?;
    for recorded in [None, Some("media")] {
        let native = NativeNames { resources: recorded.map(|name| (owner.clone(), name.to_owned())).into_iter().collect(), ..NativeNames::default() };
        let intent = placed(&document, target(&document)?, &native).map_err(PlanError::Refused)?;
        let shares = intent.resources.instances.iter().flat_map(|instance| &instance.shares).map(|share| (share.native_name.as_str(), share.object())).collect::<Vec<_>>();
        assert_eq!(shares, [("shop-files", "media")], "after the app owned {recorded:?}");
    }
    Ok(())
}

#[test]
fn recovery_finds_every_declared_reader_of_the_same_object_on_the_same_server() -> Result<(), Failure> {
    let account = r#""db":{"postgres":{}},"files":{"bucket":{}}"#;
    let apps = [app("shop", account), app("api", account), app("desk", DB), app("blog", DB), app("archive", DB)];
    let fields = r#","instances":[
        {"service":"postgres","id":"instance:main"},
        {"service":"postgres","id":"instance:old","serves":["app:archive"]},
        {"service":"bucket","id":"instance:files"}
    ],"overrides":[
        {"app":"app:shop","resources":{"db":{"adopt":"ledger"},"files":{"adopt":"media"}}},
        {"app":"app:api","resources":{"db":{"existing":"ledger"},"files":{"existing":"media"}}},
        {"app":"app:desk","resources":{"db":{"existing":"ledger"}}},
        {"app":"app:blog","resources":{"db":{"existing":"posts"}}},
        {"app":"app:archive","resources":{"db":{"existing":"ledger"}}}
    ]"#;
    let intent = planned(&production(&apps, fields))?.map_err(PlanError::Refused)?;
    let database = "app:shop/database:db".parse::<Address>()?;
    let bucket = "app:shop/bucket:files".parse::<Address>()?;
    let api = "app:api/database:db".parse::<Address>()?;
    let desk = "app:desk/database:db".parse::<Address>()?;
    let files = "app:api/bucket:files".parse::<Address>()?;
    let expected = BTreeSet::from([(&database, &api), (&database, &desk), (&bucket, &files)]);
    assert_eq!(intent.dependencies.readers().collect::<BTreeSet<_>>(), expected);
    Ok(())
}

#[test]
fn published_names_never_change() -> Result<(), Failure> {
    let desk = app("photo-desk", r#""mainDb":{"postgres":{}},"Files":{"bucket":{}},"sessionCache":{"cache":{}},"loginState":{"kv":{}},"orderEvents":{"stream":{}}"#);
    let ingest = app("ingest2", r#""db":{"postgres":{}},"THUMBS":{"bucket":{}}"#);
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{desk},{ingest}]}}"#))?;
    let intent = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?;
    let shares = intent.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (share.owner.to_string(), instance.name.as_ref(), share.native_name.as_str())));
    let want = [
        ("app:ingest2/bucket:THUMBS", "bucket-app-ingest2-thumbs", "ingest2-thumbs"),
        ("app:ingest2/database:db", "main-app-ingest2-db", "ingest2_db"),
        ("app:photo-desk/bucket:Files", "bucket-app-photo-desk-files", "photo-desk-files"),
        ("app:photo-desk/cache:sessionCache", "cache-app-photo-desk-sessioncache", "photo-desk_sessioncache"),
        ("app:photo-desk/database:mainDb", "main-app-photo-desk-maindb", "photo-desk_maindb"),
        ("app:photo-desk/kv:loginState", "kv-app-photo-desk-loginstate", "photo-desk_loginstate"),
        ("app:photo-desk/stream:orderEvents", "main-app-photo-desk-orderevents", "photo-desk_orderevents"),
    ];
    assert_eq!(
        shares.sorted_unstable().collect::<Vec<_>>(),
        want.map(|(owner, instance, native_name)| (owner.to_owned(), instance, native_name)),
        "a derived name is recorded by every deployment that used it"
    );
    Ok(())
}
