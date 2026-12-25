use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use jiff::Timestamp;
use jiff::civil::date;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana::machine::Capacity;
use zirbana_accounts::look_once;
use zirbana_accounts_tests::{Outcome, Unplugged, google_key, online};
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

#[rstest]
#[case::aws(json!({ "aws.ec2": { "instanceType": "c8g.large", "region": "us-east-1" } }), "AWS cannot be reached")]
#[case::azure(json!({ "azure.virtualMachine": { "subscription": "prod", "region": "westus2", "size": "B1s" } }), "Azure cannot be reached")]
#[case::digitalocean(json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb" } }), "DigitalOcean cannot be reached")]
#[case::google(json!({ "google.compute": { "project": "shop", "zone": "us-east1-b", "machineType": "e2-small" } }), "Google Cloud cannot be reached")]
#[case::hostinger(json!({ "hostinger.vps": { "plan": "KVM 2" } }), "Hostinger cannot be reached")]
fn a_command_looks_once_at_a_supplier_nobody_reaches(#[case] capacity: Value, #[case] want: &str) -> Outcome {
    let key = google_key("shop")?;
    let stated = [
        ("AWS_ACCESS_KEY_ID", "trial"),
        ("AWS_SECRET_ACCESS_KEY", "trial"),
        ("AZURE_ACCESS_TOKEN", "trial"),
        ("DIGITALOCEAN_TOKEN", "trial"),
        ("GOOGLE_SERVICE_ACCOUNT_JSON", &key),
        ("HOSTINGER_API_TOKEN", "trial"),
    ];
    let accounts = Accounts::new(&stated.map(|(name, value)| (name.into(), SecretString::from(value))).into(), false);
    let machine: Capacity = serde_path_to_error::deserialize(capacity)?;
    let scope = BillingScope::of(&machine).ok_or("the machine has a billing account")?;
    online(Unplugged, async |_| {
        let ask = async || {
            let (began, bill) = (Instant::now(), accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await);
            Ok::<_, Box<dyn Error>>((bill.err().ok_or("nobody can read the bill")?.to_string(), began.elapsed()))
        };
        let [(first, waited), (second, repeated)] = look_once(async { Ok::<_, Box<dyn Error>>([ask().await?, ask().await?]) }).await?;
        assert_eq!([first.as_str(), &second], [want; 2]);
        assert!(repeated < Duration::from_secs(1) && waited < Duration::from_secs(20), "the first look took {waited:?}, the second {repeated:?}");
        Ok(())
    })
}
