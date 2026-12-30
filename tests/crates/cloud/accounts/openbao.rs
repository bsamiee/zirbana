use core::{assert_matches, num::NonZero};

use reqwest::StatusCode;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana_accounts::{ProviderError, openbao::Client};
use zirbana_accounts_tests::{Answers, Outcome, online};

use crate::fixtures::InTurn;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_entry_is_read_at_its_mount_namespace_and_version() -> Outcome {
    let vault = Answers(|request| {
        let is_selected = request.headers().get("X-Vault-Namespace").is_some_and(|namespace| namespace == "production");
        let is_entry = request.uri().path_and_query().is_some_and(|address| address == "/proxy/v1/team/kv/data/services/api?version=3");
        (is_entry && is_selected).then(|| json!({ "data": { "data": { "PORT": "5432" }, "metadata": { "version": 3 } } }))
    });
    online(vault, async |_| {
        let client = Client::connect("https://vault.example/proxy".parse()?, "trial")?;
        let found = client.secret("team/kv/", "services/api", NonZero::new(3), Some("production")).await?.ok_or("the entry is missing")?;
        assert_eq!((found.version.as_deref(), found.value.get("PORT").map(SecretString::expose_secret)), (Some("3"), Some("5432")));
        Ok(())
    })
}

#[rstest]
#[case::no_entry(404, json!({ "errors": [] }), Ok(false))]
#[case::no_mount(404, json!({ "errors": ["no handler for route"] }), Err(Some(StatusCode::NOT_FOUND)))]
#[case::deleted(404, json!({ "data": { "data": null, "metadata": { "version": 2, "deletion_time": "2026-12-01T00:00:00Z" } } }), Err(None))]
#[case::destroyed(404, json!({ "data": { "data": null, "metadata": { "version": 2, "destroyed": true } } }), Err(None))]
#[case::newer_version(200, json!({ "data": { "data": { "PORT": "5432" }, "metadata": { "version": 3 } } }), Err(None))]
#[case::unidentified_version(200, json!({ "data": { "data": { "PORT": "5432" } } }), Err(None))]
fn an_entry_without_the_requested_version_is_no_missing_entry(#[case] status: u16, #[case] body: Value, #[case] want: Result<bool, Option<StatusCode>>) -> Outcome {
    online(InTurn::new([(status, body)]), async |_| {
        let read = Client::connect("https://vault.example".parse()?, "trial")?.secret("kv", "services/api", NonZero::new(2), None).await;
        assert_eq!(read.map(|found| found.is_some()).map_err(|failure| failure.status()), want);
        Ok(())
    })
}

#[test]
fn a_secret_that_is_no_text_stays_out_of_the_failure() -> Outcome {
    let vault = Answers(|_| Some(json!({ "data": { "data": { "PIN": 127_493 }, "metadata": { "version": 1 } } })));
    online(vault, async |_| {
        let read = Client::connect("https://vault.example".parse()?, "trial")?.secret("kv", "services/api", None, None).await;
        assert_matches!(read, Err(failure @ ProviderError::Unusable { .. }) if !format!("{failure:?}").contains("127493"));
        Ok(())
    })
}
