use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, aws_sdk::policies::Statement};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::anonymous(json!({ "Principal": "*" }), true, true)]
#[case::every_account(json!({ "Principal": { "AWS": ["*"] } }), true, true)]
#[case::every_federated_user(json!({ "Principal": { "Federated": "*" } }), true, false)]
#[case::all_but_one_role(json!({ "NotPrincipal": { "AWS": "arn:aws:iam::123456789012:role/readers" } }), true, false)]
#[case::one_role(json!({ "Principal": { "AWS": "arn:aws:iam::123456789012:role/readers" } }), false, false)]
fn a_statement_that_names_everyone_can_still_leave_somebody_out(#[case] principal: Value, #[case] names: bool, #[case] covers: bool) -> Result<(), ProviderError> {
    let fields = [("Effect".to_owned(), "Deny".into()), ("Action".to_owned(), "*".into())];
    let statement = Provider::Aws.decode::<Statement>(fields.into_iter().chain(principal.as_object().cloned().unwrap_or_default()).collect::<Value>())?;
    assert_eq!((statement.names_everyone(), statement.covers_everyone()), (names, covers), "{principal}");
    Ok(())
}
