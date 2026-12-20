use itertools::Itertools;
use nonempty_collections::nebts;
use rstest::rstest;
use zirbana_document::catalog::Member;
use zirbana_document::category::Category;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::Os;
use zirbana_document::identity::{Kind, Owner};
use zirbana_document::provider::{Form, aws};
use zirbana_plan::resources::resolved;
use zirbana_plan::services::Hosting;

use super::{Failure, ONE, app, document, planned, realized};
use crate::document::{assert_refusals, checked, decode, thing};

// --- [IDENTITIES] ----------------------------------------------------------------------

#[test]
fn each_share_keeps_its_native_name_and_its_independent_instance() -> Result<(), Failure> {
    let document = decode(include_str!("../fixtures/definitions/spellings-full/document.json"))?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
    let shares = resources
        .instances
        .iter()
        .flat_map(|instance| instance.shares.iter().map(move |share| (share.owner.to_string(), instance.name().as_ref(), share.spelling.as_str())))
        .sorted_unstable()
        .collect::<Vec<_>>();
    assert_eq!(
        shares,
        [
            ("ingest2.THUMBS", "object-storage-app-ingest2-thumbs", "ingest2-thumbs"),
            ("ingest2.db", "main-app-ingest2-db", "ingest2_db"),
            ("photo-desk.Files", "object-storage-app-photo-desk-files", "photo-desk-files"),
            ("photo-desk.loginState", "key-value-app-photo-desk-loginstate", "photo-desk_loginstate"),
            ("photo-desk.mainDb", "main-app-photo-desk-maindb", "photo-desk_maindb"),
            ("photo-desk.orderEvents", "main-app-photo-desk-orderevents", "photo-desk_orderevents"),
            ("photo-desk.sessionCache", "cache-app-photo-desk-sessioncache", "photo-desk_sessioncache"),
        ]
        .map(|(owner, instance, spelling)| (owner.to_owned(), instance, spelling))
    );
    Ok(())
}

#[rstest]
#[case::machine_pooler_reserves_its_service_name("", true)]
#[case::hosted_postgres_leaves_the_name_available(r#","place":[{"thing":"instance:ledger","on":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}}]"#, false)]
fn only_a_machine_database_claims_its_pooler_name(#[case] form: &str, #[case] reserves_pooler: bool) -> Result<(), Failure> {
    let text = document(&[], &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:ledger"}},{{"part":"cache","id":"instance:ledger-pgbouncer"}}]{form}"#));
    if reserves_pooler {
        let refusal = Refusal::Duplicate { subject: thing(Kind::Instance, "ledger-pgbouncer")?, by: nebts![thing(Kind::Instance, "ledger")?, thing(Kind::Instance, "ledger-pgbouncer")?] };
        assert_refusals(&text, planned, &[refusal], form);
    } else {
        let placement = realized(&text)?;
        let got = placement
            .resources
            .instances
            .iter()
            .map(|instance| (instance.name().as_ref(), instance.category, &instance.placed.form))
            .sorted_unstable_by_key(|(name, ..)| *name)
            .collect::<Vec<_>>();
        let database = Hosting::Vendor(Form::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned(), credential: None }));
        let cache = Hosting::Machine { member: Member::Valkey, on: "machine:web".parse()? };
        assert_eq!(got, [("ledger", Category::RelationalDatabase, &database), ("ledger-pgbouncer", Category::Cache, &cache)]);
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
fn reserved_bucket_names_are_refused_after_case_folding(#[case] application: &str, #[case] key: &str, #[case] spelling: Option<&str>) -> Result<(), Failure> {
    let source = app(application, &format!(r#","needs":{{"{key}":{{"bucket":{{}}}}}}"#));
    let text = format!(r#"{{"schema":"<version>","backend":"studio","apps":[{source}]}}"#);
    let owner = Owner::App { app: format!("app:{application}").parse()?, key: key.parse()? };
    match spelling {
        None => {
            let refused = Refusal::Unhonored { subject: Subject::Owner(owner).into(), field: Field::Name, by: By::Spelling, within: Subject::Local.into() };
            assert_refusals(&text, |text| checked(text).map(|result| result.and_then(|document| resolved(&document, Os::Linux))), &[refused], key);
        }
        Some(spelling) => {
            let resources = resolved(&decode(&text)?, Os::Linux).map_err(Failure::Declaration)?;
            let shares = resources.instances.iter().flat_map(|instance| &instance.shares).map(|share| (&share.owner, share.spelling.as_str())).collect::<Vec<_>>();
            assert_eq!(shares, [(&owner, spelling)]);
        }
    }
    Ok(())
}
