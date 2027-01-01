use rstest::rstest;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::duplex;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::development::fixtures::holder::serve;
use zirbana_deployment::host::Run;
use zirbana_leases::{Client, LeaseError};

use crate::environments::host;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::neither_an_app_nor_resources(json!({}), "fixture")]
#[case::both_an_app_and_resources(json!({ "app": "notes", "resources": [{ "key": "db", "request": { "postgres": {} } }] }), "fixture")]
#[case::no_resource(json!({ "resources": [] }), "fixture")]
#[case::one_key_twice(json!({ "resources": [{ "key": "db", "request": { "postgres": {} } }, { "key": "db", "request": { "kv": {} } }] }), "db")]
#[case::two_definitions_beside_a_resource_that_states_no_servers(
    json!({ "resources": [
        { "key": "db", "request": { "postgres": {} }, "local": {} }, { "key": "carts", "request": { "kv": {} } },
        { "key": "photos", "request": { "bucket": {} }, "local": { "postgres": { "jit": "off" } } }
    ] }),
    "photos"
)]
#[tokio::test]
async fn a_fixture_that_no_lease_can_serve_is_refused_by_name(#[case] request: Value, #[case] subject: &str) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let (run, host, (near, far)) = (Run::new("hold"), host(home.path())?, duplex(4096));
    let leasing = async { Client::new(near).lease::<IgnoredAny>(&request).await.map(drop) };
    let (served, leased) = tokio::join!(serve(&run, &host, far), leasing);
    served?;
    let Err(LeaseError::Refused(refusal)) = leased else { return Err(format!("{request} is answered with {leased:?}").into()) };
    assert!(refusal.to_string().starts_with(&format!("`{subject}`: ")), "{refusal}");
    Ok(())
}
