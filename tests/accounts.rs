use core::assert_matches;
use core::error::Error;

use jiff::Timestamp;
use jiff::civil::date;
use secrecy::SecretString;
use serde_json::json;
use zirbana::machine::Capacity;
use zirbana_deployment::accounts::{AccountError, Accounts, BillingScope};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_named_credential_that_is_incomplete_never_reads_the_bill_of_the_default_account() -> Result<(), Box<dyn Error>> {
    let stated = [("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id")];
    let accounts = Accounts::new(&stated.map(|(name, value)| (name.into(), SecretString::from(value))).into(), true);
    let machine: Capacity = serde_path_to_error::deserialize(json!({ "aws.ec2": { "instanceType": "c8g.large", "region": "us-east-1", "credential": "CAPACITY" } }))?;
    let scope = BillingScope::of(&machine).ok_or("a machine on EC2 has a billing account")?;
    let bill = accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await;
    assert_matches!(bill.map(drop), Err(AccountError::MissingCredential { credential, .. }) if credential.variables().all(|variable| variable.starts_with("CAPACITY_AWS_")));
    Ok(())
}
