#![cfg(target_os = "linux")]

use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};

use jiff::Timestamp;
use jiff::civil::{Date, date};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, aws, azure, digitalocean, google, hostinger};
use zirbana_accounts_tests::{Answers, Bytes, Loss, Outcome, Request, Shelf, google_key, online, swept};
use zirbana_costs::charges::ChargeCategory::{Adjustment, Credit, Purchase, Tax, Usage};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Charge, ChargeCategory};

// --- [FIXTURES] ------------------------------------------------------------------------

const NOVEMBER: Range<Date> = date(2026, 11, 1)..date(2026, 12, 5);

const AWS_CHARGES: [(Date, ChargeCategory, &str); 6] = [
    (date(2026, 11, 1), Usage, "10.40"),
    (date(2026, 11, 1), Tax, "2.18"),
    (date(2026, 11, 1), Credit, "-10.40"),
    (date(2026, 11, 21), Usage, "0.05"),
    (date(2026, 11, 22), Usage, "0.52"),
    (date(2026, 12, 1), Purchase, "100"),
];

fn asked<'request>(request: &'request Request<Bytes>, field: &str) -> Option<&'request str> {
    request.uri().query()?.split('&').filter_map(|pair| pair.split_once('=')).find(|(name, _)| *name == field).map(|(_, value)| value)
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let row = |day: &str, amount: &str| json!({ "usage_team_urn": "do:team:1", "start_date": day, "total_amount": amount, "region": "nyc3", "sku": "1-DO-DROP-0109", "description": "web (c-2-4GiB)", "group_description": "" });
    let page = |rows: Vec<Value>, pages: u64| json!({ "data_points": rows, "total_items": 3, "total_pages": pages, "current_page": 1 });
    match (request.uri().path(), asked(request, "page")) {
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
    static LOOKS: AtomicUsize = AtomicUsize::new(0);
    let cell = |day: &str, category: &str, cost: &str| json!({ "f": [{ "v": json!({ "chargePeriodStart": day, "chargeCategory": category, "billedCost": cost, "billingCurrency": "EUR", "consumedQuantity": "1", "consumedUnit": "hour" }).to_string() }] });
    let job = json!({ "projectId": "shop", "jobId": "job-1", "location": "EU" });
    let column = |name: &str| json!({ "name": name, "type": "STRING" });
    match request.uri().path() {
        "/v1/projects/shop/billingInfo" => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        "/bigquery/v2/projects/shop/datasets/billing/tables/export" => {
            let resource = json!({ "name": "resource", "type": "RECORD", "fields": [column("name"), column("global_name")] });
            Some(json!({ "type": "TABLE", "timePartitioning": { "type": "DAY" }, "schema": { "fields": [column("cost_type"), resource] } }))
        }
        "/bigquery/v2/projects/shop/datasets/billing/tables/view" => Some(json!({ "type": "VIEW", "schema": { "fields": [column("cost_type")] } })),
        "/bigquery/v2/projects/shop/queries" => {
            let asked = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
            let sql = asked.get("query")?.as_str()?;
            if sql.contains("`shop.billing.view`") {
                let is_plain = !sql.contains("_PARTITIONTIME") && !sql.contains("resource.");
                return is_plain.then(|| json!({ "jobReference": job, "jobComplete": true, "rows": [cell("2026-11-01", "Usage", "1.10")] }));
            }
            LOOKS.store(0, Ordering::Relaxed);
            let is_bounded = sql.contains("_PARTITIONTIME >= TIMESTAMP(\"2026-10-31\")") && sql.contains("COALESCE(resource.global_name, resource.name, ");
            is_bounded.then(|| json!({ "jobReference": job, "jobComplete": false }))
        }
        "/bigquery/v2/projects/shop/queries/job-1" if asked(request, "pageToken").is_some_and(|token| token == "2") =>
            Some(json!({ "jobReference": job, "jobComplete": true, "rows": [cell("2026-11-02", "Tax", "0.19")] })),
        "/bigquery/v2/projects/shop/queries/job-1" if LOOKS.fetch_add(1, Ordering::Relaxed) < 3 => Some(json!({ "jobReference": job, "jobComplete": false })),
        "/bigquery/v2/projects/shop/queries/job-1" =>
            Some(json!({ "jobReference": job, "jobComplete": true, "pageToken": "2", "rows": [cell("2026-11-01", "Usage", "1.10"), cell("2026-11-01", "Credit", "-1.10")] })),
        _ => None,
    }
}

fn aws(request: &Request<Bytes>) -> Option<Value> {
    if request.body().starts_with(b"Action=GetCallerIdentity") {
        return Some(json!("<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"));
    }
    let target = request.headers().get("x-amz-target")?.to_str().ok()?.rsplit('.').next()?;
    let body = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let stated = |pointer: &str| body.pointer(pointer).and_then(Value::as_str);
    let day = |day: &str, groups: Value| json!({ "TimePeriod": { "Start": day, "End": "2026-12-05" }, "Groups": groups, "Estimated": false });
    let metrics = |cost: &str| json!({ "UnblendedCost": { "Amount": cost, "Unit": "USD" }, "UsageQuantity": { "Amount": "1", "Unit": "N/A" } });
    let group = |service: &str, detail: &str, cost: &str| json!({ "Keys": [service, detail], "Metrics": metrics(cost) });
    let (compute, storage) = ("Amazon Elastic Compute Cloud - Compute", "Amazon Simple Storage Service");
    let kinds = ["/Filter/And/1/Dimensions/Key", "/Filter/And/1/Not/Dimensions/Key"].map(|pointer| stated(pointer) == Some("RECORD_TYPE"));
    let period = (stated("/TimePeriod/Start")?, stated("/TimePeriod/End")?);
    let answer = match (target, stated("/GroupBy/1/Key")?, kinds, period, stated("/NextPageToken")) {
        ("GetCostAndUsage", "REGION", [false, true], ("2026-11-01", "2026-11-22"), None) =>
            json!({ "ResultsByTime": [day("2026-11-01", json!([group(compute, "eu-central-1", "10.40")]))], "NextPageToken": "2" }),
        ("GetCostAndUsage", "REGION", [false, true], ("2026-11-01", "2026-11-22"), Some("2")) => json!({ "ResultsByTime": [day("2026-11-21", json!([group(storage, "eu-central-1", "0.05")]))] }),
        ("GetCostAndUsage", "REGION", [false, true], ("2026-11-22", "2026-12-05"), None) => json!({ "ResultsByTime": [day("2026-11-22", json!([group(compute, "eu-central-1", "0.52")]))] }),
        ("GetCostAndUsage", "RECORD_TYPE", [true, false], ("2026-11-01", "2026-12-05"), None) =>
            json!({ "ResultsByTime": [day("2026-11-01", json!([group("Tax", "Tax", "2.18"), group(compute, "Credit", "-10.40")])), day("2026-12-01", json!([group("AWS Support", "Fee", "100")]))] }),
        ("GetCostAndUsageWithResources", "RESOURCE_ID", [false, true], ("2026-11-22", "2026-12-05"), None) => json!({ "ResultsByTime": [day("2026-11-22", json!([group(compute, "i-1", "0.52")]))] }),
        _ => return None,
    };
    Some(answer)
}

fn aws_without_resources(request: &Request<Bytes>) -> Option<Value> {
    let is_detailed = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"WithResources"));
    (!is_detailed).then(|| aws(request))?
}

async fn aws_account(address: &str) -> aws::Account {
    let config = aws::connect(aws::Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-east-1")).await;
    aws::Account::new(&config.into_builder().endpoint_url(address).build(), Location::default())
}

fn azure_subscription() -> Outcome<azure::Subscription> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location::default() })
}

fn google_export(key: &str, table: &str) -> Outcome<Export> {
    let project = google::Project { client: google::Client::connect(google::Credential::ServiceAccount(key))?, id: "shop".to_owned(), location: Location::default() };
    Ok(Export { project, table: Some(table.to_owned()) })
}

fn priced(want: &[(Date, ChargeCategory, &str)]) -> Result<Vec<(Date, ChargeCategory, Decimal)>, rust_decimal::Error> {
    want.iter().map(|(day, category, cost)| Ok((*day, *category, cost.parse()?))).collect()
}

fn billed(charges: &[Charge]) -> Vec<(Date, ChargeCategory, Decimal)> { charges.iter().map(|charge| (charge.period_start, charge.category, charge.billed_cost)).collect() }

fn reports_what_is_missing(supplier: fn(&Request<Bytes>) -> Option<Value>, open: &impl AsyncFn(&str) -> Outcome<Box<dyn Billing>>, want: &[(Date, ChargeCategory, &str)]) -> Outcome {
    let want = priced(want)?;
    online(Answers(supplier), async |internet| {
        let at = "2026-12-05T00:00:00Z".parse::<Timestamp>()?;
        let account = open(&internet.address).await?;
        let whole = account.statement(NOVEMBER, at).await?;
        assert_eq!((billed(&whole.charges), whole.warnings), (want.clone(), Vec::new()), "every charge of the period, once");
        for (fault, loss) in Loss::EVERY {
            let billing = async |line: &_| {
                let statement = internet.losing(line, loss, account.statement(NOVEMBER, at)).await;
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
    reports_what_is_missing(digitalocean, &async |_: &str| Ok(Box::new(digitalocean::Client::connect("token")?) as Box<dyn Billing>), &want)
}

#[test]
fn azure_names_every_charge_it_could_not_read() -> Outcome {
    let want = [(date(2026, 11, 1), Usage, "0.009865586851323632"), (date(2026, 11, 2), Purchase, "180"), (date(2026, 11, 3), Tax, "2.5"), (date(2026, 11, 3), Adjustment, "-1")];
    let open = async |_: &str| Ok(Box::new(azure_subscription()?) as Box<dyn Billing>);
    reports_what_is_missing(azure, &open, &want)
}

#[test]
fn google_names_every_charge_it_could_not_read() -> Outcome {
    let key = google_key("shop")?;
    let open = async |_: &str| Ok(Box::new(google_export(&key, "shop.billing.export")?) as Box<dyn Billing>);
    reports_what_is_missing(google, &open, &[(date(2026, 11, 1), Usage, "1.10"), (date(2026, 11, 1), Credit, "-1.10"), (date(2026, 11, 2), Tax, "0.19")])
}

#[test]
fn google_reads_a_view_that_has_neither_partitions_nor_resources() -> Outcome {
    let key = google_key("shop")?;
    online(Answers(google), async |_| {
        let statement = google_export(&key, "shop.billing.view")?.statement(NOVEMBER, Timestamp::UNIX_EPOCH).await?;
        assert_eq!((billed(&statement.charges), statement.warnings), (priced(&[(date(2026, 11, 1), Usage, "1.10")])?, Vec::new()), "a view shows what it has");
        Ok(())
    })
}

#[test]
fn aws_names_every_charge_it_could_not_read_and_counts_no_day_twice() -> Outcome {
    reports_what_is_missing(aws, &async |address: &str| Ok(Box::new(aws_account(address).await) as Box<dyn Billing>), &AWS_CHARGES)
}

#[test]
fn aws_reads_by_region_the_days_it_may_not_read_by_resource() -> Outcome {
    online(Answers(aws_without_resources), async |internet| {
        let statement = aws_account(&internet.address).await.statement(NOVEMBER, "2026-12-05T00:00:00Z".parse()?).await?;
        assert_eq!((billed(&statement.charges), statement.warnings.len()), (priced(&AWS_CHARGES)?, 1), "the detail is missing, the charges are not");
        Ok(())
    })
}

#[test]
fn azure_names_the_service_region_and_meter_of_a_charge() -> Outcome {
    online(Answers(azure), async |_| {
        let statement = azure_subscription()?.statement(NOVEMBER, Timestamp::UNIX_EPOCH).await?;
        let named = statement.charges.iter().map(|charge| [&charge.service_name, &charge.region_id, &charge.description, &charge.resource_group].map(Option::as_deref)).collect::<Vec<_>>();
        assert_eq!(
            named,
            [[Some("Storage"), Some("EU West"), Some("P10 LRS Disk"), Some("shop")], [Some("Virtual Machines"), None, None, None], [None; 4], [None; 4]],
            "an unassigned value is no value"
        );
        Ok(())
    })
}

#[test]
fn digitalocean_states_the_currency_of_every_balance() -> Outcome {
    online(Answers(digitalocean), async |_| {
        let statement = digitalocean::Client::connect("token")?.statement(NOVEMBER, Timestamp::UNIX_EPOCH).await?;
        assert_eq!(
            statement.balances.iter().map(|balance| (balance.name, balance.billing_currency.as_str())).collect::<Vec<_>>(),
            [("account", "USD"), ("month to date", "USD"), ("usage", "USD")],
            "an amount has a currency"
        );
        Ok(())
    })
}

#[test]
fn hostinger_says_that_it_lists_no_charges() -> Outcome {
    online(Shelf::hostinger(|_| ()), async |_| {
        let statement = hostinger::Client::connect("token")?.statement(NOVEMBER, Timestamp::UNIX_EPOCH).await?;
        assert_eq!((statement.charges.len(), statement.warnings.len(), statement.subscriptions.len()), (0, 1, 1), "no charge is not a charge of zero");
        Ok(())
    })
}
