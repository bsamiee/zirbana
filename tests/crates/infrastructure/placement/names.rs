use itertools::Itertools;
use rstest::rstest;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::provider::aws;
use zirbana::reference::Address;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::{Hosting, NativeNames};
use zirbana_project_tests::{assert_refused, decode};

use super::{ONE, app, document, planned, realized};
use crate::Failure;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn each_share_keeps_its_native_name_and_its_independent_instance() -> Result<(), Failure> {
    let document = decode(include_str!("../../../fixtures/definitions/spellings-full/document.json"))?;
    let resources = resolved(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
    let shares = resources
        .instances
        .iter()
        .flat_map(|instance| instance.shares.iter().map(move |share| (share.owner.to_string(), instance.name().as_ref(), share.native_name.as_str())))
        .sorted_unstable()
        .collect::<Vec<_>>();
    assert_eq!(
        shares,
        [
            ("app:ingest2/bucket:THUMBS", "object-storage-app-ingest2-thumbs", "ingest2-thumbs"),
            ("app:ingest2/database:db", "main-app-ingest2-db", "ingest2_db"),
            ("app:photo-desk/bucket:Files", "object-storage-app-photo-desk-files", "photo-desk-files"),
            ("app:photo-desk/cache:sessionCache", "cache-app-photo-desk-sessioncache", "photo-desk_sessioncache"),
            ("app:photo-desk/database:mainDb", "main-app-photo-desk-maindb", "photo-desk_maindb"),
            ("app:photo-desk/kv:loginState", "key-value-app-photo-desk-loginstate", "photo-desk_loginstate"),
            ("app:photo-desk/stream:orderEvents", "main-app-photo-desk-orderevents", "photo-desk_orderevents"),
        ]
        .map(|(owner, instance, native_name)| (owner.to_owned(), instance, native_name))
    );
    Ok(())
}

#[rstest]
#[case::machine_pooler_reserves_its_service_name("", true)]
#[case::hosted_postgres_leaves_the_name_available(r#","hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}"#, false)]
fn only_a_machine_database_claims_its_pooler_name(#[case] offering: &str, #[case] reserves_pooler: bool) -> Result<(), Failure> {
    let text = document(&[], &format!(r#"{ONE},"instances":[{{"service":"postgres","id":"instance:ledger"{offering}}},{{"service":"cache","id":"instance:ledger-pgbouncer"}}]"#));
    if reserves_pooler {
        assert_refused(planned(&text)?, &["`instance:ledger-pgbouncer` <- `instance:ledger`"], offering);
    } else {
        let placement = realized(&text)?;
        let got =
            placement.resources.instances.iter().map(|instance| (instance.name().as_ref(), instance.category, &instance.placed.hosting)).sorted_unstable_by_key(|(name, ..)| *name).collect::<Vec<_>>();
        let database = Hosting::Provider(HostedService::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned(), credential: None }));
        let cache = Hosting::Machine { engine: ServiceEngine::Valkey, on: "machine:web".parse()? };
        assert_eq!(got, [("ledger", ServiceKind::RelationalDatabase, &database), ("ledger-pgbouncer", ServiceKind::Cache, &cache)]);
    }
    Ok(())
}

#[rstest]
#[case::access_point_alias_suffix("shop", "S3Alias", None)]
#[case::account_regional_namespace_suffix("shop", "An", None)]
#[case::reserved_prefix("sthree", "Assets", None)]
#[case::documentation_prefix("amzn-s3-demo", "Assets", None)]
#[case::outside_the_suffix("shop", "S3AliasData", Some("shop-s3aliasdata"))]
#[case::shorter_than_the_suffix("shop", "S3Alia", Some("shop-s3alia"))]
#[case::outside_the_prefix("sthreefold", "Assets", Some("sthreefold-assets"))]
fn amazon_s3_reserves_bucket_names_after_case_folding(#[case] application: &str, #[case] key: &str, #[case] native_name: Option<&str>) -> Result<(), Failure> {
    let source = app(application, &format!(r#","resources":{{"{key}":{{"bucket":{{}}}}}}"#));
    let text = document(&[source], &format!(r#"{ONE},"hosted":[{{"aws.objectStorage":{{"region":"eu-west-1"}}}}]"#));
    let owner = format!("app:{application}/bucket:{key}").parse::<Address>()?;
    match native_name {
        None => {
            assert_refused(planned(&text)?, &[&format!("`{owner}`")], key);
        }
        Some(native_name) => {
            let resources = realized(&text)?.resources;
            let shares = resources.instances.iter().flat_map(|instance| &instance.shares).map(|share| (&share.owner, share.native_name.as_str())).collect::<Vec<_>>();
            assert_eq!(shares, [(&owner, native_name)]);
        }
    }
    Ok(())
}
