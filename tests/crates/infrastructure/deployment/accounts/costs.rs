use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::date;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana::literal;
use zirbana::names::VariableName;
use zirbana::project::Version;
use zirbana::reference::Address;
use zirbana_accounts::fail_fast;
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, Unplugged, connected, google_key, online};
use zirbana_costs::prices::{Charge, Measure, Usage};
use zirbana_costs::rates::{Currency, Period, Rate};
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::accounts::{AccountError, Accounts, BilledAccount, BillingScope, Secrets};
use zirbana_deployment::host::Run;
use zirbana_deployment::observation::cost::{Listing, read};

use super::{droplet, project};
use crate::environments::Checkout;
use crate::filesystems::{filestore, media};

// --- [FIXTURES] ------------------------------------------------------------------------

fn accounts<'stated>(stated: impl IntoIterator<Item = (&'stated str, &'stated str)>, native: bool) -> Accounts {
    Secrets::new(stated.into_iter().map(|(name, value)| (name.to_owned(), SecretString::from(value))).collect(), native).accounts()
}

async fn bill(accounts: &Accounts, scope: &BillingScope) -> Result<(usize, BTreeSet<String>), AccountError> {
    let statement = accounts.statement(scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0)).await?;
    Ok((statement.charges.len(), statement.failures))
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
    let charge = json!({ "chargePeriodStart": "2026-02-01", "chargeCategory": "Usage", "billedCost": "1.10", "billingCurrency": "EUR", "subAccountId": "shop" });
    match request.uri().path() {
        "/v1/projects/shop/billingInfo" => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        "/bigquery/v2/projects/shop/queries" if str::from_utf8(request.body()).ok()?.contains("FROM `finance.billing.gcp_billing_export_v1_1`") =>
            Some(json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "jobComplete": false })),
        "/bigquery/v2/projects/shop/queries/export" => Some(json!({ "jobComplete": true, "rows": [{ "f": [{ "v": charge.to_string() }] }], "pageToken": "" })),
        _ => None,
    }
}

fn price_list(request: &Request<Bytes>) -> Option<Value> {
    let (rate, unit) = match request.uri().path().strip_prefix("/v2/catalog/product-groups/")? {
        "volume-volumes/skus" => ("0.00015", "GIB_PER_HOUR"),
        "volume-volume-snapshots/skus" => ("0.00009", "GIB_PER_HOUR"),
        "droplet-snapshots/skus" => ("0.00008", "GIB_PER_HOUR"),
        "reserved-ips/skus" => ("0.00595", "HOUR"),
        _ => return None,
    };
    Some(json!({ "skus": [{ "sku": "1", "attributes": [], "prices": [{ "currency": "USD", "unit": unit, "rate": rate }] }], "next_page_token": "" }))
}

fn without_a_list_of_snapshots(request: &Request<Bytes>) -> Option<Value> { if request.uri().path().contains("snapshots") { None } else { price_list(request) } }

fn stocked() -> Outcome<Checkout> {
    let stock = project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "existing": "7", "capacity": droplet() }],
            "disks": [{ "id": "disk:data", "on": "machine:web", "size": "50GiB" }],
            "snapshots": [{ "id": "snapshot:before", "source": "disk:data" }],
            "images": [{ "id": "image:base", "machine": "machine:web" }],
            "addresses": [{ "id": "address:edge", "on": "machine:web" }]
        }]
    }))?;
    Ok(Checkout::of(stock)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_named_credential_that_is_incomplete_never_reads_the_bill_of_the_default_account() {
    let accounts = accounts([("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id")], true);
    let name = literal!(VariableName, "CAPACITY");
    let scope = BillingScope { account: BilledAccount::Aws { region: "us-east-1".to_owned() }, credential: Some(name.clone()) };
    assert_matches!(bill(&accounts, &scope).await, Err(AccountError::MissingCredential { credential: Secret::Credential { scope: Some(prefix), .. }, .. }) if prefix == name);
}

#[rstest]
#[case::aws(BilledAccount::Aws { region: "us-east-1".to_owned() })]
#[case::azure(BilledAccount::Azure { subscription: "prod".to_owned() })]
#[case::digitalocean(BilledAccount::Digitalocean)]
#[case::google(BilledAccount::Google { project: "shop".to_owned(), export: None })]
#[case::hostinger(BilledAccount::Hostinger)]
fn a_command_looks_once_at_a_supplier_nobody_reaches(#[case] account: BilledAccount) -> Outcome {
    let accounts = match &account {
        BilledAccount::Aws { .. } => accounts([("AWS_ACCESS_KEY_ID", "trial"), ("AWS_SECRET_ACCESS_KEY", "trial")], false),
        BilledAccount::Azure { .. } => accounts([("AZURE_ACCESS_TOKEN", "trial")], false),
        BilledAccount::Digitalocean => accounts([("DIGITALOCEAN_TOKEN", "trial")], false),
        BilledAccount::Google { project, .. } => accounts([("GOOGLE_SERVICE_ACCOUNT_JSON", google_key(project)?.as_str())], false),
        BilledAccount::Hostinger => accounts([("HOSTINGER_API_TOKEN", "trial")], false),
    };
    let scope = BillingScope { account, credential: None };
    online(Unplugged, async |internet| {
        let ask = async || {
            let result = bill(&accounts, &scope).await;
            assert_matches!(result, Ok((0, failures)) if !failures.is_empty());
            internet.connections()
        };
        let [first, repeated] = fail_fast(async { [ask().await, ask().await] }).await;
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
        let scope = BillingScope { account: BilledAccount::Azure { subscription: "prod".to_owned() }, credential: prefix.clone() };
        let host = [
            ("IDENTITY_ENDPOINT", Some(internet.address.as_str())),
            ("IDENTITY_HEADER", Some("trial")),
            ("IDENTITY_SERVER_THUMBPRINT", None),
            ("AZURE_AUTHORITY_HOST", (prefix.is_some() || !native).then_some("other.invalid")),
        ];
        let (_, failures) = temp_env::with_vars(host, || runtime.block_on(bill(&accounts, &scope)))?;
        assert_eq!(failures, BTreeSet::new());
        Ok(())
    })
}

#[rstest]
#[case::with_the_export_of_its_project("shop", 1, 0)]
#[case::with_the_export_of_another_project_alone("mail", 0, 1)]
fn an_account_that_holds_a_database_alone_is_asked_for_its_bill(#[case] project_id: &str, #[case] charges: usize, #[case] omissions: usize) -> Outcome {
    let trial = Checkout::of(project(&json!({
        "schema": Version::VERSION, "backend": "studio",
        "apps": [{ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }],
            "hosted": [{ "google.cloudSql": { "project": "shop", "region": "europe-west3", "tier": "db-custom-2-8192" } }],
            "instances": [{ "id": "instance:main", "service": "postgres" }],
            "billingExports": { (project_id): "finance.billing.gcp_billing_export_v1_1" }
        }]
    }))?)?;
    let key = google_key("shop")?;
    connected(Answers(exported), |_, runtime| {
        let run = Run::new("cost", trial.host.started);
        let reading = Box::pin(read(&run, &trial.document, &trial.environment, &trial.host, Some(date(2026, 2, 1)..date(2026, 2, 2))));
        let billing = temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(&key), || runtime.block_on(reading))?.billing.ok_or("no bill was asked for")?;
        let billed = billing.accounts.iter().map(|account| {
            let statement = account.evidence.as_ref().map(|statement| (statement.charges.len(), statement.omissions.len(), statement.failures.len()));
            (account.resources.iter().join(","), statement.ok())
        });
        assert_eq!(billed.collect::<Vec<_>>(), [("instance:main".to_owned(), Some((charges, omissions, 0)))], "{billing}");
        assert_eq!(billing.unread, BTreeSet::from(["machine:web".parse()?]), "nobody bills a server somebody else runs");
        Ok(())
    })
}

#[test]
fn a_cost_report_prices_each_disk_snapshot_image_and_address_from_the_list_of_its_supplier() -> Outcome {
    let trial = stocked()?;
    connected(Answers(price_list), |_, runtime| {
        let run = Run::new("cost", trial.host.started);
        let reading = Box::pin(read(&run, &trial.document, &trial.environment, &trial.host, None));
        let report = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(reading))?;
        let quoted = report.quotes.iter().map(|quote| {
            let prices = quote.evidence.iter().flat_map(|listing| match listing {
                Listing::Asset(estimate) => estimate.prices.as_slice(),
                Listing::Machine(_) | Listing::Database(_) => &[],
            });
            (quote.resources.iter().join(","), prices.map(|price| price.charge.clone()).collect::<Vec<_>>())
        });
        let want = [("disk:data", "0.0075", Measure::Item), ("snapshot:before", "0.00009", Measure::Gibibyte), ("image:base", "0.00008", Measure::Gibibyte), ("address:edge", "0", Measure::Item)];
        let want = want.into_iter().map(|(resource, amount, measure)| Ok((resource.to_owned(), vec![Charge::Usage(Usage { amount: amount.parse()?, measure, period: Period::Hour, .. })])));
        assert_eq!(quoted.collect::<BTreeMap<_, _>>(), want.collect::<Result<_, rust_decimal::Error>>()?, "{report}");
        assert_eq!(report.unpriced, BTreeSet::new(), "{report}");
        assert_eq!(report.total, [Rate::new("0.0075".parse()?, Currency::USD, Period::Hour)?], "{report}");
        let unrated = ["snapshot:before", "image:base"].map(str::parse).into_iter().collect::<Result<BTreeSet<Address>, _>>()?;
        assert_eq!(report.unrated, unrated, "nobody knows their size, and the address is free while a server has it: {report}");
        Ok(())
    })
}

#[test]
fn a_cost_report_adds_up_what_a_shared_filesystem_costs_each_hour_and_names_its_traffic_beside_it() -> Outcome {
    let trial = Checkout::of(project(&media())?)?;
    let key = google_key("shop")?;
    connected(Answers(filestore::<4_096>), |_, runtime| {
        let run = Run::new("cost", trial.host.started);
        let reading = Box::pin(read(&run, &trial.document, &trial.environment, &trial.host, None));
        let report = temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(&key), || runtime.block_on(reading))?;
        let media = BTreeSet::from(["shared-filesystem:media".parse::<Address>()?]);
        let total = report.total.iter().map(|rate| rate.over(Period::Month).round_dp(6).normalize().to_string()).collect::<Vec<_>>();
        assert_eq!((total, &report.unrated, &report.unpriced), (vec!["460.8".to_owned()], &media, &BTreeSet::new()), "{report}");
        Ok(())
    })
}

#[rstest]
#[case::whose_size_nobody_knows(price_list, false)]
#[case::whose_price_list_cannot_be_read(without_a_list_of_snapshots, true)]
fn a_cost_report_is_partial_only_while_a_read_fails(#[case] list: fn(&Request<Bytes>) -> Option<Value>, #[case] is_partial: bool) -> Outcome {
    let trial = stocked()?;
    connected(Answers(list), |_, runtime| {
        let run = Run::new("cost", trial.host.started);
        let reading = Box::pin(read(&run, &trial.document, &trial.environment, &trial.host, None));
        let report = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(reading))?;
        let snapshot = "snapshot:before".parse::<Address>()?;
        assert_eq!((report.unrated.contains(&snapshot), report.is_partial()), (true, is_partial), "{report}");
        Ok(())
    })
}
