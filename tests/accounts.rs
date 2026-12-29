use core::assert_matches;

use jiff::Timestamp;
use jiff::civil::date;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::machine::Capacity;
use zirbana::names::VariableName;
use zirbana::provider::Store;
use zirbana_accounts::{ProviderError, look_once};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, Unplugged, connected, google_key, online};
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::accounts::requirements::unheld;
use zirbana_deployment::accounts::{AccountError, Accounts, BilledAccount, BillingScope, Secrets};

// --- [FIXTURES] ------------------------------------------------------------------------

fn accounts<'stated>(stated: impl IntoIterator<Item = (&'stated str, &'stated str)>, native: bool) -> Accounts {
    Secrets::new(stated.into_iter().map(|(name, value)| (name.to_owned(), SecretString::from(value))).collect(), native).accounts()
}

async fn bill(accounts: &Accounts, scope: BillingScope<'_>) -> Result<(usize, Vec<String>), AccountError> {
    let statement = accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await?;
    Ok((statement.charges.len(), statement.warnings))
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

#[test]
fn an_incomplete_azure_workload_identity_cannot_select_the_hosts_managed_identity() -> Outcome {
    let store: Store = serde_path_to_error::deserialize(json!({ "azure.blob": { "account": "shop", "container": "state", "credential": "TEAM" } }))?;
    let supplied = ["TEAM_AZURE_CLIENT_ID", "TEAM_AZURE_FEDERATED_TOKEN_FILE", "AZURE_TENANT_ID"];
    let refused = unheld([(Secret::from(&store), Subject::Backend)], |name| supplied.contains(&name), true);
    assert_matches!(refused, Err(faults) if faults.first().at.subject == Subject::Backend);
    Ok(())
}

#[tokio::test]
async fn a_named_credential_that_is_incomplete_never_reads_the_bill_of_the_default_account() {
    let accounts = accounts([("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id")], true);
    let name = literal!(VariableName, "CAPACITY");
    let scope = BillingScope { account: BilledAccount::Aws { region: "us-east-1" }, credential: Some(&name) };
    assert_matches!(bill(&accounts, scope).await, Err(AccountError::MissingCredential { credential: Secret::Credential { scope: Some(prefix), .. }, .. }) if prefix == name);
}

#[rstest]
#[case::aws(BilledAccount::Aws { region: "us-east-1" })]
#[case::azure(BilledAccount::Azure { subscription: "prod" })]
#[case::digitalocean(BilledAccount::Digitalocean)]
#[case::google(BilledAccount::Google { project: "shop", export: None })]
#[case::hostinger(BilledAccount::Hostinger)]
fn a_command_looks_once_at_a_supplier_nobody_reaches(#[case] account: BilledAccount<'static>) -> Outcome {
    let accounts = match account {
        BilledAccount::Aws { .. } => accounts([("AWS_ACCESS_KEY_ID", "trial"), ("AWS_SECRET_ACCESS_KEY", "trial")], false),
        BilledAccount::Azure { .. } => accounts([("AZURE_ACCESS_TOKEN", "trial")], false),
        BilledAccount::Digitalocean => accounts([("DIGITALOCEAN_TOKEN", "trial")], false),
        BilledAccount::Google { project, .. } => accounts([("GOOGLE_SERVICE_ACCOUNT_JSON", google_key(project)?.as_str())], false),
        BilledAccount::Hostinger => accounts([("HOSTINGER_API_TOKEN", "trial")], false),
    };
    let scope = BillingScope { account, credential: None };
    online(Unplugged, async |internet| {
        let ask = async || {
            let result = bill(&accounts, scope).await;
            match account {
                BilledAccount::Aws { .. } | BilledAccount::Hostinger => assert_matches!(result, Err(AccountError::Provider(ProviderError::Unreachable { .. }))),
                BilledAccount::Google { .. } => assert_matches!(result, Ok((0, warnings)) if warnings.len() == 2),
                BilledAccount::Azure { .. } | BilledAccount::Digitalocean => assert_matches!(result, Ok((0, warnings)) if !warnings.is_empty()),
            }
            internet.connections()
        };
        let [first, repeated] = look_once(async { [ask().await, ask().await] }).await;
        assert!(first > 0);
        assert_eq!(repeated, first);
        Ok(())
    })
}

#[rstest]
#[case::from_the_environment(None, true)]
#[case::from_doppler(None, false)]
#[case::under_a_prefix(Some(literal!(VariableName, "CLIENT_A")), true)]
fn a_client_id_alone_signs_in_as_that_identity_of_the_host(#[case] prefix: Option<VariableName>, #[case] native: bool) -> Outcome {
    connected(Answers(azure_host), |internet, runtime| {
        let name = prefix.as_ref().map_or_else(|| "AZURE_CLIENT_ID".to_owned(), |prefix| format!("{prefix}_AZURE_CLIENT_ID"));
        let accounts = accounts([(name.as_str(), "identity-a")], native);
        let scope = BillingScope { account: BilledAccount::Azure { subscription: "prod" }, credential: prefix.as_ref() };
        let host = [
            ("IDENTITY_ENDPOINT", Some(internet.address.as_str())),
            ("IDENTITY_HEADER", Some("trial")),
            ("IDENTITY_SERVER_THUMBPRINT", None),
            ("AZURE_AUTHORITY_HOST", (prefix.is_some() || !native).then_some("other.invalid")),
        ];
        let (_, warnings) = temp_env::with_vars(host, || runtime.block_on(bill(&accounts, scope)))?;
        assert!(warnings.is_empty(), "{warnings:?}");
        Ok(())
    })
}

#[rstest]
#[case::of_its_project(json!({ "shop": "finance.billing.gcp_billing_export_v1_1" }), 1, 0)]
#[case::of_another_project_alone(json!({ "mail": "finance.billing.gcp_billing_export_v1_1" }), 0, 1)]
fn the_bill_of_a_google_project_comes_from_the_export_its_environment_names(#[case] exports: Value, #[case] charges: usize, #[case] warnings: usize) -> Outcome {
    let machine: Capacity = serde_path_to_error::deserialize(json!({ "google.compute": { "project": "shop", "zone": "us-east1-b", "machineType": "e2-small" } }))?;
    let production: Environment = serde_path_to_error::deserialize(json!({ "id": "environment:production", "billingExports": exports }))?;
    let scope = BillingScope::of(&machine, &production).ok_or("the machine has a billing account")?;
    let key = google_key("shop")?;
    online(Answers(exported), async |_| {
        let accounts = accounts([("GOOGLE_SERVICE_ACCOUNT_JSON", key.as_str())], false);
        let (billed, unread) = bill(&accounts, scope).await?;
        assert_eq!((billed, unread.len()), (charges, warnings), "{unread:?}");
        Ok(())
    })
}
