use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use jiff::Timestamp;
use jiff::civil::date;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::machine::Capacity;
use zirbana_accounts::look_once;
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, Unplugged, connected, google_key, online};
use zirbana_deployment::accounts::{AccountError, Accounts, BillingScope};

// --- [FIXTURES] ------------------------------------------------------------------------

fn production(exports: &Value) -> Result<Environment, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(json!({ "id": "environment:production", "billingExports": exports }))
}

fn azure_host(request: &Request<Bytes>) -> Option<Value> {
    let stated = |header: &str| request.headers().get(header).and_then(|value| value.to_str().ok());
    match (stated("x-identity-header"), stated("authorization")) {
        (Some("trial"), _) if request.uri().query()?.contains("client_id=identity-a") => Some(json!({ "access_token": "token-a", "expires_on": "4102444800", "resource": "", "token_type": "Bearer" })),
        (_, Some("Bearer token-a")) => Some(json!({ "properties": { "columns": [], "rows": [], "nextLink": null } })),
        _ => None,
    }
}

fn exported(request: &Request<Bytes>) -> Option<Value> {
    let charge = json!({ "chargePeriodStart": "2026-02-01", "chargeCategory": "Usage", "billedCost": "1.10", "billingCurrency": "EUR" });
    match request.uri().path() {
        "/v1/projects/shop/billingInfo" => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        "/bigquery/v2/projects/shop/queries" if str::from_utf8(request.body()).ok()?.contains("FROM `finance.billing.gcp_billing_export_v1_1`") =>
            Some(json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "jobComplete": false })),
        "/bigquery/v2/projects/shop/queries/export" => Some(json!({ "jobComplete": true, "rows": [{ "f": [{ "v": charge.to_string() }] }], "pageToken": "" })),
        _ => None,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_named_credential_that_is_incomplete_never_reads_the_bill_of_the_default_account() -> Result<(), Box<dyn Error>> {
    let stated = [("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id")];
    let accounts = Accounts::new(&stated.map(|(name, value)| (name.into(), SecretString::from(value))).into(), true);
    let machine: Capacity = serde_path_to_error::deserialize(json!({ "aws.ec2": { "instanceType": "c8g.large", "region": "us-east-1", "credential": "CAPACITY" } }))?;
    let production = production(&json!({}))?;
    let scope = BillingScope::of(&machine, &production).ok_or("a machine on EC2 has a billing account")?;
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
    let production = production(&json!({}))?;
    let scope = BillingScope::of(&machine, &production).ok_or("the machine has a billing account")?;
    online(Unplugged, async |_| {
        let ask = async || {
            let (began, bill) = (Instant::now(), accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await);
            (bill.map_or_else(|error| error.to_string(), |statement| statement.warnings.join("\n")), began.elapsed())
        };
        let [(first, waited), (second, repeated)] = look_once(async { [ask().await, ask().await] }).await;
        assert!(first.contains(want) && first == second, "{first}\n{second}");
        assert!(repeated < Duration::from_secs(1) && waited < Duration::from_mins(1), "the first look took {waited:?}, the second {repeated:?}");
        Ok(())
    })
}

#[rstest]
#[case::from_the_environment(None, true)]
#[case::from_doppler(None, false)]
#[case::under_a_prefix(Some("CLIENT_A"), true)]
fn a_client_id_alone_signs_in_as_that_identity_of_the_host(#[case] prefix: Option<&str>, #[case] native: bool) -> Outcome {
    connected(Answers(azure_host), |internet, runtime| {
        let name = prefix.map_or_else(|| "AZURE_CLIENT_ID".to_owned(), |prefix| format!("{prefix}_AZURE_CLIENT_ID"));
        let accounts = Accounts::new(&[(name, SecretString::from("identity-a"))].into(), native);
        let machine: Capacity = serde_path_to_error::deserialize(json!({ "azure.virtualMachine": { "subscription": "prod", "region": "westus2", "size": "B1s", "credential": prefix } }))?;
        let production = production(&json!({}))?;
        let scope = BillingScope::of(&machine, &production).ok_or("the machine has a billing account")?;
        let bill = accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0));
        let host = [("IDENTITY_ENDPOINT", Some(internet.address.as_str())), ("IDENTITY_HEADER", Some("trial")), ("IDENTITY_SERVER_THUMBPRINT", None)];
        let statement = temp_env::with_vars(host, || runtime.block_on(bill))?;
        assert_eq!(statement.warnings, Vec::<String>::new());
        Ok(())
    })
}

#[rstest]
#[case::of_its_project(json!({ "shop": "finance.billing.gcp_billing_export_v1_1" }), 1, 0)]
#[case::of_another_project_alone(json!({ "mail": "finance.billing.gcp_billing_export_v1_1" }), 0, 1)]
fn the_bill_of_a_google_project_comes_from_the_export_its_environment_names(#[case] exports: Value, #[case] charges: usize, #[case] warnings: usize) -> Outcome {
    let key = google_key("shop")?;
    online(Answers(exported), async |_| {
        let accounts = Accounts::new(&[("GOOGLE_SERVICE_ACCOUNT_JSON".to_owned(), SecretString::from(key))].into(), false);
        let machine: Capacity = serde_path_to_error::deserialize(json!({ "google.compute": { "project": "shop", "zone": "us-east1-b", "machineType": "e2-small" } }))?;
        let production = production(&exports)?;
        let scope = BillingScope::of(&machine, &production).ok_or("the machine has a billing account")?;
        let statement = accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await?;
        assert_eq!((statement.charges.len(), statement.warnings.len()), (charges, warnings), "{:?}", statement.warnings);
        Ok(())
    })
}
