use core::ops::Range;

use jiff::Timestamp;
use jiff::civil::{Date, date};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, aws, aws_sdk::AccessKey, azure, digitalocean, google, hostinger};
use zirbana_accounts_tests::{Answers, Bytes, Loss, Outcome, Request, Shelf, google_key, online, swept};
use zirbana_costs::charges::ChargeCategory::{Adjustment, Credit, Purchase, Tax, Usage};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Charge, ChargeCategory};

// --- [FIXTURES] ------------------------------------------------------------------------

const BILLING_PERIOD: Range<Date> = date(2026, 11, 1)..date(2026, 12, 5);

const COMPUTE: &str = "Amazon Elastic Compute Cloud - Compute";

const AWS_COSTS: [([&str; 5], &str); 9] = [
    (["2026-11-01", COMPUTE, "eu-central-1", "i-1", "Usage"], "10.40"),
    (["2026-11-01", COMPUTE, "eu-central-1", "NoResourceId", "Credit"], "-10.40"),
    (["2026-11-01", "Tax", "NoRegion", "NoResourceId", "Tax"], "2.18"),
    (["2026-11-02", "AWS Support (Business)", "NoRegion", "NoResourceId", "Support"], "29"),
    (["2026-11-21", "Amazon Simple Storage Service", "eu-central-1", "shop", "Usage"], "0.05"),
    (["2026-11-22", COMPUTE, "eu-central-1", "i-1", "SavingsPlanCoveredUsage"], "0.52"),
    (["2026-11-23", COMPUTE, "NoRegion", "NoResourceId", "SavingsPlanNegation"], "-0.52"),
    (["2026-11-24", COMPUTE, "eu-central-1", "NoResourceId", "EdpDiscount"], "-0.03"),
    (["2026-12-01", "AWS Marketplace", "NoRegion", "NoResourceId", "Fee"], "100"),
];

const AWS_CHARGES: [(Date, ChargeCategory, &str); 9] = [
    (date(2026, 11, 1), Usage, "10.40"),
    (date(2026, 11, 1), Credit, "-10.40"),
    (date(2026, 11, 1), Tax, "2.18"),
    (date(2026, 11, 2), Purchase, "29"),
    (date(2026, 11, 21), Usage, "0.05"),
    (date(2026, 11, 22), Usage, "0.52"),
    (date(2026, 11, 23), Usage, "-0.52"),
    (date(2026, 11, 24), Adjustment, "-0.03"),
    (date(2026, 12, 1), Purchase, "100"),
];

fn query_parameter<'request>(request: &'request Request<Bytes>, name: &str) -> Option<&'request str> {
    request.uri().query()?.split('&').filter_map(|pair| pair.split_once('=')).find_map(|(key, value)| (key == name).then_some(value))
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let row = |day: &str, amount: &str| {
        json!({ "usage_team_urn": "do:team:1", "start_date": day, "total_amount": amount, "region": "nyc3", "sku": "1-DO-DROP-0109", "description": "web (c-2-4GiB)",
        "group_description": "" })
    };
    let page = |rows: Vec<Value>, pages: u64| json!({ "data_points": rows, "total_items": 3, "total_pages": pages, "current_page": 1 });
    match (request.uri().path(), query_parameter(request, "page")) {
        ("/v2/account", _) => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        ("/v2/customers/my/balance", _) => Some(json!({ "month_to_date_balance": "23.44", "account_balance": "12.23", "month_to_date_usage": "11.21", "generated_at": "2026-12-05T15:09:21Z" })),
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", Some("1")) => Some(page(vec![row("2026-11-01", "0.86")], 2)),
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", Some("2")) => Some(page(vec![row("2026-12-01", "2.57")], 2)),
        ("/v2/billing/my/insights/2026-12-02/2026-12-04", _) => Some(page(vec![row("2026-12-02", "-0.43")], 1)),
        _ => None,
    }
}

fn azure(request: &Request<Bytes>) -> Option<Value> {
    const KNOWN_TO_EVERY_AGREEMENT: [&str; 8] = ["ChargeType", "Meter", "MeterCategory", "MeterSubcategory", "PartNumber", "ResourceId", "ResourceLocation", "ServiceName"];
    let asked = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let is_accepted = asked.pointer("/dataset/grouping")?.as_array()?.iter().all(|group| group.get("name").and_then(Value::as_str).is_some_and(|name| KNOWN_TO_EVERY_AGREEMENT.contains(&name)));
    let columns = ["PreTaxCost", "UsageQuantity", "UsageDate", "ResourceId", "ResourceLocation", "ServiceName", "PartNumber", "Meter", "ChargeType", "Currency"].map(|name| json!({ "name": name }));
    let disk = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data";
    let rows = if request.uri().query()?.contains("skiptoken") {
        json!([[2.5, 0, 20_261_103, "", "Unassigned", "", "", "", "Tax", "USD"], [-1, 0, 20_261_103, "", "", "", "", "", "Refund", "USD"]])
    } else {
        json!([[0.009_865_586_851_323_632, 24, 20_261_101, disk, "EU West", "Storage", "AAD-1", "P10 LRS Disk", "Usage", "USD"], [
            1.8e2,
            1,
            20_261_102,
            "",
            "Unassigned",
            "Virtual Machines",
            "",
            "",
            "Purchase",
            "USD"
        ]])
    };
    let next =
        (!request.uri().query()?.contains("skiptoken")).then_some("https://management.azure.com/subscriptions/prod/providers/Microsoft.CostManagement/query?api-version=2026-06-01&$skiptoken=2");
    is_accepted.then(|| json!({ "properties": { "columns": columns, "rows": rows, "nextLink": next } }))
}

fn google(request: &Request<Bytes>) -> Option<Value> {
    let row = |day: &str, category: &str, cost: &str| {
        let charge = json!({ "chargePeriodStart": day, "chargeCategory": category, "billedCost": cost, "billingCurrency": "EUR", "consumedQuantity": "1", "consumedUnit": "hour" });
        json!({ "f": [{ "v": charge.to_string() }] })
    };
    let page = |rows: &[Value], next: &str| Some(json!({ "jobComplete": true, "rows": rows, "pageToken": next }));
    match (request.uri().path(), query_parameter(request, "pageToken").unwrap_or_default()) {
        ("/v1/projects/shop/billingInfo", _) => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        ("/bigquery/v2/projects/shop/queries", _) => {
            let asked = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
            let sql = asked.get("query")?.as_str()?;
            let is_bounded = ["_PARTITIONTIME >= TIMESTAMP(\"2026-10-31\")", "COALESCE(resource.global_name, resource.name)"].iter().all(|part| sql.contains(part));
            is_bounded.then(|| json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "jobComplete": false }))
        }
        ("/bigquery/v2/projects/shop/queries/export", "2") => page(&[row("2026-11-02", "Tax", "0.19")], ""),
        ("/bigquery/v2/projects/shop/queries/export", _) => page(&[row("2026-11-01", "Usage", "1.10"), row("2026-11-01", "Credit", "-1.10")], "2"),
        _ => None,
    }
}

fn aws(request: &Request<Bytes>) -> Option<Value> {
    if request.body().starts_with(b"Action=GetCallerIdentity") {
        return Some(json!("<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"));
    }
    let body = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let text = |pointer: &str| body.pointer(pointer).and_then(Value::as_str);
    let record_types = |pointer: &str| Some(body.pointer(pointer)?.as_array()?.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let [included, excluded] = ["/Filter/And/1/Dimensions/Values", "/Filter/And/1/Not/Dimensions/Values"].map(record_types);
    let (period, dimension) = (text("/TimePeriod/Start")?..text("/TimePeriod/End")?, text("/GroupBy/1/Key")?);
    let is_asked = |([day, .., record_type], _): &([&str; 5], &str)| {
        period.contains(day) && included.as_ref().is_none_or(|kinds| kinds.contains(record_type)) && excluded.as_ref().is_none_or(|kinds| !kinds.contains(record_type))
    };
    let page = text("/NextPageToken").map_or(Some(0), |token| token.parse::<usize>().ok())?;
    let mut rows = AWS_COSTS.into_iter().filter(is_asked).skip(page);
    let days = rows.next().map(|([day, service, region, resource, record_type], cost)| {
        let detail = match dimension {
            "REGION" => region,
            "RESOURCE_ID" => resource,
            _ => record_type,
        };
        let metrics = json!({ "UnblendedCost": { "Amount": cost, "Unit": "USD" }, "UsageQuantity": { "Amount": "1", "Unit": "N/A" } });
        json!({ "TimePeriod": { "Start": day, "End": "2026-12-05" }, "Groups": [{ "Keys": [service, detail], "Metrics": metrics }], "Estimated": false })
    });
    Some(json!({ "ResultsByTime": days.into_iter().collect::<Value>(), "NextPageToken": rows.next().map(|_| (page + 1).to_string()) }))
}

fn aws_without_resources(request: &Request<Bytes>) -> Option<Value> {
    let is_detailed = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"WithResources"));
    (!is_detailed).then(|| aws(request))?
}

async fn aws_account(address: &str) -> aws::Account {
    let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-east-1")).await;
    aws::Account::new(&config.into_builder().endpoint_url(address).build(), Location::default())
}

fn priced(want: &[(Date, ChargeCategory, &str)]) -> Result<Vec<(Date, ChargeCategory, Decimal)>, rust_decimal::Error> {
    want.iter().map(|(day, category, cost)| Ok((*day, *category, cost.parse()?))).collect()
}

fn billed(charges: &[Charge]) -> Vec<(Date, ChargeCategory, Decimal)> { charges.iter().map(|charge| (charge.period_start, charge.category, charge.billed_cost)).collect() }

fn assert_complete_or_reported<Account: Billing>(supplier: fn(&Request<Bytes>) -> Option<Value>, open: &impl AsyncFn(&str) -> Outcome<Account>, expected: &[(Date, ChargeCategory, &str)]) -> Outcome {
    let want = priced(expected)?;
    online(Answers(supplier), async |internet| {
        let at = "2026-12-05T00:00:00Z".parse::<Timestamp>()?;
        let account = open(&internet.address).await?;
        let whole = account.statement(BILLING_PERIOD, at).await?;
        assert_eq!((billed(&whole.charges), whole.warnings), (want.clone(), Vec::new()), "every charge of the period, once");
        for (fault, loss) in Loss::EVERY {
            let billing = async |line: &_| {
                let statement = internet.losing(line, loss, account.statement(BILLING_PERIOD, at)).await;
                let is_told = statement.as_ref().map_or(true, |statement| !statement.warnings.is_empty() || billed(&statement.charges) == want);
                assert!(is_told, "{line} {loss}: charges are missing and nothing says so: {statement:?}");
                Outcome::Ok(())
            };
            swept(fault, billing).await?;
        }
        Ok(())
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_names_every_charge_it_could_not_read() -> Outcome {
    let want = [(date(2026, 11, 1), Usage, "0.86"), (date(2026, 12, 1), Usage, "2.57"), (date(2026, 12, 2), Usage, "-0.43")];
    assert_complete_or_reported(digitalocean, &async |_: &str| digitalocean::Client::connect("token").map_err(Into::into), &want)
}

#[test]
fn azure_names_every_charge_it_could_not_read() -> Outcome {
    let want = [(date(2026, 11, 1), Usage, "0.009865586851323632"), (date(2026, 11, 2), Purchase, "180"), (date(2026, 11, 3), Tax, "2.5"), (date(2026, 11, 3), Adjustment, "-1")];
    let open = async |_: &str| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        Ok(azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location::default() })
    };
    assert_complete_or_reported(azure, &open, &want)
}

#[test]
fn google_names_every_charge_it_could_not_read() -> Outcome {
    let key = google_key("shop")?;
    let open = async |_: &str| {
        let project = google::Project { client: google::Client::connect(google::Credential::ServiceAccount(&key))?, id: "shop".to_owned(), location: Location::default() };
        Ok(Export { project, table: Some("shop.billing.gcp_billing_export_resource_v1_1".to_owned()) })
    };
    assert_complete_or_reported(google, &open, &[(date(2026, 11, 1), Usage, "1.10"), (date(2026, 11, 1), Credit, "-1.10"), (date(2026, 11, 2), Tax, "0.19")])
}

#[test]
fn aws_reports_unreadable_charges_and_counts_each_charge_once() -> Outcome { assert_complete_or_reported(aws, &async |address: &str| Ok(aws_account(address).await), &AWS_CHARGES) }

#[test]
fn aws_falls_back_to_region_when_resource_charges_are_unavailable() -> Outcome {
    online(Answers(aws_without_resources), async |internet| {
        let statement = aws_account(&internet.address).await.statement(BILLING_PERIOD, "2026-12-05T00:00:00Z".parse()?).await?;
        assert_eq!((billed(&statement.charges), statement.warnings.len()), (priced(&AWS_CHARGES)?, 1), "the detail is missing, the charges are not");
        Ok(())
    })
}

#[test]
fn hostinger_reports_subscriptions_and_unavailable_charges() -> Outcome {
    online(Shelf::hostinger(|_| ()), async |_| {
        let statement = hostinger::Client::connect("token")?.statement(BILLING_PERIOD, Timestamp::UNIX_EPOCH).await?;
        assert_eq!((statement.charges.len(), statement.warnings.len(), statement.subscriptions.len()), (0, 1, 1), "no charge is not a charge of zero");
        Ok(())
    })
}
