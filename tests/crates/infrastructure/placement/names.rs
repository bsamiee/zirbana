use std::collections::BTreeMap;

use itertools::Itertools;
use proptest::collection::btree_map;
use proptest::prelude::{ProptestConfig, Strategy, prop_assert_eq};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_placement::PlanError;
use zirbana_placement::placement::placed;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_placement_tests::{Backend, backends};
use zirbana_project_tests::{assert_refused, checked, decode};

use crate::{Failure, app, planned, production};

// --- [VALUES] --------------------------------------------------------------------------

const DB: &str = r#""db":{"postgres":{}}"#;

const S3: &str = r#","hosted":[{"aws.objectStorage":{"region":"eu-west-1"}}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn crowds() -> impl Strategy<Value = String> {
    let names = select(["shop".to_owned(), "shop-api".to_owned(), "s".repeat(50), "s".repeat(63)].to_vec());
    let keys = select(["db", "api_db", "x"].map(str::to_owned).into_iter().chain([47, 48, 58].map(|length| "k".repeat(length))).collect::<Vec<_>>());
    let stated = select(vec![r#"{"postgres":{}}"#, r#"{"postgres":{}}"#, r#"{"stream":{}}"#, r#"{"bucket":{}}"#, r#"{"cache":{}}"#, r#"{"bucket":{"name":"x"}}"#]);
    let drawn = btree_map(names, btree_map(keys, stated, 1..=3), 1..=2);
    (drawn, option::of(select(vec!["postgres", "bucket"]))).prop_map(|(apps, shared)| {
        let members = apps.iter().map(|(name, requests)| app(name, &requests.iter().map(|(key, request)| format!(r#""{key}":{request}"#)).join(",")));
        let instances = shared.map(|service| format!(r#"{{"service":"{service}","id":"instance:shared"}}"#)).into_iter().join("");
        format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}],"local":{{"instances":[{instances}]}}}}"#, { members }.join(","))
    })
}

fn names<P>(instances: &[Instance<P>]) -> (BTreeMap<Address, Name>, BTreeMap<Address, String>) {
    let shares = || instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    let messages = shares().flat_map(|(_, share)| share.kind.messages().map(|message| (message.name.clone(), message.native_name.clone())));
    let held = shares().map(|(instance, share)| (share.owner.clone(), instance.name.clone()));
    let declared = instances.iter().filter_map(|instance| Some((instance.declared.as_ref()?.into(), instance.name.clone())));
    (held.chain(declared).collect(), shares().map(|(_, share)| (share.owner.clone(), share.native_name.clone())).chain(messages).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn accepted_names_are_distinct_and_legal_wherever_they_are_read(#[strategy = crowds()] crowd: String) {
    let Ok(document) = checked(&crowd)? else { return Ok(()) };
    let Ok(resources) = resolved(&document, Os::Linux, &NativeNames::default()) else { return Ok(()) };
    let instances = resources.instances.iter();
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
fn a_renamed_app_keeps_every_recorded_name(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let before = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    let mut renamed = serde_json::to_string(document)?.replace("\"app:api", "\"app:store");
    renamed = renamed.replace(r#""id":"app:store""#, r#""id":"app:store","aliases":["app:api"]"#);
    let renamed = decode(&renamed)?;
    let scope = renamed.environments.first().ok_or(Failure::Missing("environment"))?;
    let renames = renamed.renames(Some(scope));
    let (instances, resources) = names(&before.resources.instances);
    let recorded = NativeNames {
        instances: instances.into_iter().map(|(owner, name)| (renames.current(&owner), name)).collect(),
        resources: resources.into_iter().map(|(owner, name)| (renames.current(&owner), name)).collect(),
    };
    let after = placed(&renamed, scope, &recorded).map_err(PlanError::Refused)?;
    prop_assert_eq!(names(&after.resources.instances), (recorded.instances, recorded.resources));
}

#[rstest]
#[case::roles_of_a_database(47, |length| (app("portfolio", &format!(r#""{}":{{"postgres":{{}}}}"#, "d".repeat(length))), format!("`app:portfolio/database:{}`", "d".repeat(length))))]
#[case::roles_of_a_stream(47, |length| (app("portfolio", &format!(r#""{}":{{"stream":{{}}}}"#, "s".repeat(length))), format!("`app:portfolio/stream:{}`", "s".repeat(length))))]
#[case::a_bucket_as_a_dns_label(53, |length| (app("portfolio", &format!(r#""{}":{{"bucket":{{}}}}"#, "f".repeat(length))), format!("`app:portfolio/bucket:{}`", "f".repeat(length))))]
#[case::login_of_a_sender_at_its_receiver(55, |length| (app(&"m".repeat(length), r#""uploads":{"queue":{"name":"uploads"}}"#), format!("`app:{}/queue:uploads`", "m".repeat(length))))]
fn a_name_is_accepted_up_to_what_its_reader_takes(#[case] longest: usize, #[case] stated: fn(usize) -> (String, String)) -> Result<(), Failure> {
    let receiver = app("desk", r#""uploads":{"receive":{"queue":{"name":"uploads"}}}"#);
    let refused = |length| planned(&production(&[stated(length).0, receiver.clone()], ""));
    assert_refused(refused(longest)?, &[], &format!("a name of {longest}"));
    assert_refused(refused(longest + 1)?, &[&stated(longest + 1).1], &format!("a name one past {longest}"));
    Ok(())
}

#[rstest]
#[case::servers_after_folding_separators(&[app("shop", r#""api_db":{"cache":{}}"#), app("shop-api", r#""db":{"cache":{}}"#)], "", &["`app:shop-api/cache:db` <- `app:shop/cache:api_db`"])]
#[case::a_pooler_and_a_server(&[], r#","instances":[{"service":"postgres","id":"instance:ledger"},{"service":"cache","id":"instance:ledger-pgbouncer"}]"#, &["`instance:ledger-pgbouncer` <- `instance:ledger`"])]
#[case::a_pooler_of_a_supplier(
    &[],
    r#","instances":[{"service":"postgres","id":"instance:ledger","hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}},{"service":"cache","id":"instance:ledger-pgbouncer"}]"#,
    &[]
)]
#[case::a_schema_owner_and_a_database_of_another_server(&[app("shop", r#""db":{"postgres":{}},"db_owner":{"postgres":{}}"#)], "", &[])]
#[case::two_logins_for_one_existing_database(
    &[app("blog", DB), app("shop", DB)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"db":{"existing":"ledger"}}},{"app":"app:shop","resources":{"db":{"existing":"ledger"}}}]"#,
    &["`app:shop/database:db` <- `app:blog/database:db`"]
)]
#[case::a_schema_owner_and_a_database_of_one_server(
    &[app("shop", r#""db":{"postgres":{}},"db_owner":{"postgres":{}}"#)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}]"#,
    &["`app:shop/database:db_owner` <- `app:shop/database:db`"]
)]
#[case::a_login_and_an_adopted_database_of_its_name(
    &[app("blog", DB), app("shop", DB)],
    r#","instances":[{"service":"postgres","id":"instance:shared"}],"overrides":[{"app":"app:blog","resources":{"db":{"existing":"ledger"}}},{"app":"app:shop","resources":{"db":{"adopt":"blog_db"}}}]"#,
    &["`app:shop/database:db` <- `app:blog/database:db`"]
)]
#[case::a_database_whose_name_clients_read_differently_in_a_url(&[app("shop", r#""db":{"postgres":{}}"#)], r#","overrides":[{"app":"app:shop","resources":{"db":{"existing":"a/b"}}}]"#, &["`app:shop/database:db`"])]
#[case::a_database_whose_name_every_client_decodes(&[app("shop", r#""db":{"postgres":{}}"#)], r#","overrides":[{"app":"app:shop","resources":{"db":{"existing":"50% é b"}}}]"#, &[])]
#[case::long_names_no_server_reads(&[app("shop", &format!(r#""db":{{"postgres":{{}}}},"{}":{{"cache":{{}}}},"{}":{{"queue":{{}}}}"#, "c".repeat(90), "q".repeat(90)))], "", &[])]
#[case::a_bucket_of_two_letters(&[app("shop", r#""files":{"bucket":{"name":"cv"}}"#)], "", &["`bucket:cv`"])]
#[case::a_bucket_ending_as_an_access_point(&[app("shop", r#""S3Alias":{"bucket":{}}"#)], S3, &["`app:shop/bucket:S3Alias`"])]
#[case::a_bucket_starting_as_amazons_own(&[app("sthree", r#""assets":{"bucket":{}}"#)], S3, &["`app:sthree/bucket:assets`"])]
#[case::a_bucket_beside_amazons_reserved_names(&[app("sthreefold", r#""S3AliasData":{"bucket":{}}"#)], S3, &[])]
fn a_name_two_things_would_share_or_a_server_reserves_is_refused(#[case] apps: &[String], #[case] fields: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let text = production(apps, fields);
    assert_refused(planned(&text)?, want, &text);
    Ok(())
}

#[test]
fn published_names_never_change() -> Result<(), Failure> {
    let document = decode(include_str!("../../../fixtures/definitions/spellings-full/document.json"))?;
    let resources = resolved(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
    let shares = resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (share.owner.to_string(), instance.name.as_ref(), share.native_name.as_str())));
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
