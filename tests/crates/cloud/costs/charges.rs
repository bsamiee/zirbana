use core::ops::Range;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use jiff::civil::{Date, date};
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, ProviderError, aws, aws_sdk::AccessKey, azure, digitalocean, google, hostinger};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Loss, Outcome, Reply, Request, Shelf, google_key, online, reply, swept};
use zirbana_costs::Gap;
use zirbana_costs::charges::ChargeCategory::{Adjustment, Credit, Purchase, Tax, Usage};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Charge, ChargeCategory, Statement};
use zirbana_costs::rates::Currency;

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
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", None) => Some(page(vec![row("2026-11-01", "0.86")], 2)),
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", Some("2")) => Some(page(vec![row("2026-12-01", "2.57")], 2)),
        ("/v2/billing/my/insights/2026-12-02/2026-12-04", _) => Some(page(vec![row("2026-12-02", "-0.43")], 1)),
        ("/v2/billing/my/insights/2025-12-01/2025-12-01", _) => Some(page(vec![row("2025-12-01", "0.31")], 1)),
        _ => None,
    }
}

fn azure(request: &Request<Bytes>) -> Option<Value> {
    const KNOWN_TO_EVERY_AGREEMENT: [&str; 8] = ["ChargeType", "Meter", "MeterCategory", "MeterSubcategory", "PartNumber", "ResourceId", "ResourceLocation", "ServiceName"];
    let asked = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let is_accepted = asked.pointer("/dataset/grouping")?.as_array()?.iter().all(|group| group.get("name").and_then(Value::as_str).is_some_and(|name| KNOWN_TO_EVERY_AGREEMENT.contains(&name)));
    let columns = ["PreTaxCost", "UsageDate", "ResourceId", "ChargeType", "Currency"].map(|name| json!({ "name": name }));
    let disk = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data";
    let rows = if request.uri().query()?.contains("skiptoken") {
        json!([[2.5, 20_261_103, "", "Tax", "USD"], [-1, 20_261_103, "", "Refund", "USD"], [-0.5, 20_261_103, "", "Credit", "USD"]])
    } else {
        json!([[0.009_865_586_851_323_632, 20_261_101, disk, "Usage", "USD"], [1.8e2, 20_261_102, "", "Purchase", "USD"]])
    };
    let next =
        (!request.uri().query()?.contains("skiptoken")).then_some("https://management.azure.com/subscriptions/prod/providers/Microsoft.CostManagement/query?api-version=2026-06-01&$skiptoken=2");
    is_accepted.then(|| json!({ "properties": { "columns": columns, "rows": rows, "nextLink": next } }))
}

fn exported(day: &str, category: &str, cost: &str, project: Option<&str>) -> Value {
    let charge = json!({ "chargePeriodStart": day, "chargeCategory": category, "billedCost": cost, "billingCurrency": "EUR", "consumedQuantity": "1", "consumedUnit": "hour", "chargeDescription": "Core", "subAccountId": project });
    json!({ "f": [{ "v": charge.to_string() }] })
}

fn google(request: &Request<Bytes>) -> Option<Value> {
    let page = |rows: &[Value], next: &str| Some(json!({ "jobComplete": true, "rows": rows, "pageToken": next }));
    match (request.uri().path(), query_parameter(request, "pageToken").unwrap_or_default()) {
        ("/v1/projects/shop/billingInfo", _) => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        ("/bigquery/v2/projects/shop/jobs", _) => {
            let asked = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
            let asked = asked.pointer("/configuration/query")?;
            let named =
                |name: &str| asked.get("queryParameters")?.as_array()?.iter().find(|parameter| parameter.get("name").and_then(Value::as_str) == Some(name))?.pointer("/parameterValue/value")?.as_str();
            let sql = asked.get("query")?.as_str()?;
            let is_bounded = ["_PARTITIONTIME >= ", "COALESCE(resource.global_name, resource.name)"].iter().all(|part| sql.contains(part));
            let is_asked = is_bounded && ["project", "first_day", "end_day"].map(named) == [Some("shop"), Some("2026-11-01"), Some("2026-12-05")];
            is_asked.then(|| json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "status": { "state": "RUNNING" } }))
        }
        ("/bigquery/v2/projects/shop/queries/export", "2") => page(&[exported("2026-11-02", "Tax", "0.19", Some("shop"))], ""),
        ("/bigquery/v2/projects/shop/queries/export", _) => page(&[exported("2026-11-01", "Usage", "1.10", Some("shop")), exported("2026-11-01", "Credit", "-1.10", Some("shop"))], "2"),
        _ => None,
    }
}

fn google_with_support(request: &Request<Bytes>) -> Option<Value> {
    let rows = || [exported("2026-11-01", "Usage", "1.10", Some("shop")), exported("2026-11-01", "Usage", "29", None), exported("2026-11-02", "Usage", "29", None)];
    let is_read = request.uri().path() == "/bigquery/v2/projects/shop/queries/export";
    if is_read { Some(json!({ "jobComplete": true, "rows": rows() })) } else { google(request) }
}

fn export(key: &str) -> Outcome<Export> {
    let project = google::Project::new(google::Client::connect(google::Credential::ServiceAccount(key))?, "shop", Location::default());
    Ok(Export { project, table: Some("shop.billing.gcp_billing_export_resource_v1_1".to_owned()) })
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

#[derive(Debug)]
struct WithoutResources(&'static str);

#[async_trait]
impl Cloud for WithoutResources {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_detailed = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"WithResources"));
        if is_detailed { reply(StatusCode::BAD_REQUEST, json!({ "__type": self.0 }).to_string()) } else { Answers(aws).answer(request).await }
    }
}

#[derive(Debug)]
struct Moved;

impl Billing for Moved {
    fn parts(&self, _: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Statement, ProviderError>>> {
        let days = [(date(2026, 10, 31), "2"), (date(2026, 11, 2), "2"), (date(2026, 11, 1), "1"), (date(2026, 12, 5), "2")];
        let parts = days.map(|(period_start, account)| {
            let charge = Charge { period_start, billed_cost: Decimal::ONE, billing_currency: Currency::USD, .. };
            Ok(Statement { billing_account_ids: [account.to_owned()].into(), ..charge.into() })
        });
        parts.map(|part| stream::iter([part]).boxed()).into()
    }
}

async fn aws_account(address: &str) -> aws::Account {
    let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-east-1")).await;
    aws::Account::new(&config.into_builder().endpoint_url(address).build(), Location::default())
}

fn priced(want: &[(Date, ChargeCategory, &str)]) -> Result<Vec<(Date, ChargeCategory, Decimal)>, rust_decimal::Error> {
    want.iter().map(|(day, category, cost)| Ok((*day, *category, cost.parse()?))).collect()
}

fn billed(charges: &[Charge]) -> Vec<(Date, ChargeCategory, Decimal)> { charges.iter().map(|charge| (charge.period_start, charge.category, charge.billed_cost)).collect() }

fn gaps(statement: &Statement) -> [usize; 2] { [false, true].map(|is_unread| statement.gaps.iter().filter(|gap| gap.is_unread() == is_unread).count()) }

fn dollars(period_start: Date, cost: &str) -> Outcome<Charge> { Ok(Charge { period_start, billed_cost: cost.parse()?, billing_currency: Currency::USD, .. }) }

fn assert_complete_or_reported<Account: Billing>(
    supplier: fn(&Request<Bytes>) -> Option<Value>,
    open: &impl AsyncFn(&str) -> Outcome<Account>,
    billing_account: &str,
    first: &Charge,
    expected: &[(Date, ChargeCategory, &str)],
) -> Outcome {
    let want = priced(expected)?;
    online(Answers(supplier), async |internet| {
        let at = "2026-12-05T00:00:00Z".parse::<Timestamp>()?;
        let account = open(&internet.address).await?;
        let whole = account.statement(BILLING_PERIOD, at).await;
        assert_eq!((billed(&whole.charges), whole.gaps), (want.clone(), BTreeSet::new()), "every charge of the period, once");
        assert_eq!(whole.charges.first(), Some(first), "what the supplier says about a charge");
        assert_eq!(whole.billing_account_ids, BTreeSet::from([billing_account.to_owned()]), "who pays");
        for (fault, loss) in Loss::EVERY {
            let billing = async |line: &_| {
                let statement = internet.losing(line, loss, account.statement(BILLING_PERIOD, at)).await;
                assert!(statement.gaps.iter().any(Gap::is_unread) || billed(&statement.charges) == want, "{line} {loss}: charges are missing and nothing says so: {statement:?}");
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
    let [region_id, sku_id, sub_account_id, description] = ["nyc3", "1-DO-DROP-0109", "do:team:1", "web (c-2-4GiB)"].map(|text| Some(text.to_owned()));
    let first = Charge { region_id, sku_id, sub_account_id, description, estimated: true, ..dollars(date(2026, 11, 1), "0.86")? };
    let want = [(date(2026, 11, 1), Usage, "0.86"), (date(2026, 12, 1), Usage, "2.57"), (date(2026, 12, 2), Usage, "-0.43")];
    assert_complete_or_reported(digitalocean, &async |_: &str| digitalocean::Client::connect("token").map_err(Into::into), "1", &first, &want)
}

#[test]
fn azure_names_every_charge_it_could_not_read() -> Outcome {
    let disk = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data".to_owned();
    let first = Charge { resource_id: Some(disk), resource_group: Some("shop".to_owned()), ..dollars(date(2026, 11, 1), "0.009865586851323632")? };
    let want = [
        (date(2026, 11, 1), Usage, "0.009865586851323632"),
        (date(2026, 11, 2), Purchase, "180"),
        (date(2026, 11, 3), Tax, "2.5"),
        (date(2026, 11, 3), Adjustment, "-1"),
        (date(2026, 11, 3), Credit, "-0.5"),
    ];
    let open = async |_: &str| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        Ok(azure::Subscription::new(client, "prod", None, Location::default()))
    };
    assert_complete_or_reported(azure, &open, "prod", &first, &want)
}

#[test]
fn google_names_every_charge_it_could_not_read() -> Outcome {
    let key = google_key("shop")?;
    let [unit, description, sub_account_id] = ["hour", "Core", "shop"].map(|text| Some(text.to_owned()));
    let first = Charge { billing_currency: "EUR".parse()?, quantity: Some(Decimal::ONE), unit, description, sub_account_id, ..dollars(date(2026, 11, 1), "1.10")? };
    let want = [(date(2026, 11, 1), Usage, "1.10"), (date(2026, 11, 1), Credit, "-1.10"), (date(2026, 11, 2), Tax, "0.19")];
    assert_complete_or_reported(google, &async |_: &str| export(&key), "billingAccounts/1", &first, &want)
}

#[test]
fn google_names_once_what_the_billing_account_pays_for_no_project() -> Outcome {
    let key = google_key("shop")?;
    online(Answers(google_with_support), async |_| {
        let statement = export(&key)?.statement(BILLING_PERIOD, Timestamp::UNIX_EPOCH).await;
        assert_eq!((billed(&statement.charges), gaps(&statement)), (priced(&[(date(2026, 11, 1), Usage, "1.10")])?, [1, 0]), "{statement}");
        Ok(())
    })
}

#[rstest]
#[case::named_by_nobody(None)]
#[case::with_other_columns(Some("shop.billing.gcp_billing_export_focus_1"))]
fn google_names_its_billing_account_without_an_export_it_can_read(#[case] table: Option<&str>) -> Outcome {
    let key = google_key("shop")?;
    online(Answers(google), async |_| {
        let statement = Export { table: table.map(str::to_owned), ..export(&key)? }.statement(BILLING_PERIOD, Timestamp::UNIX_EPOCH).await;
        assert_eq!((gaps(&statement), statement.billing_account_ids), ([1, 0], BTreeSet::from(["billingAccounts/1".to_owned()])));
        Ok(())
    })
}

#[test]
fn hostinger_reports_subscriptions_and_leaves_out_every_charge() -> Outcome {
    online(Shelf::hostinger(|_| ()), async |_| {
        let statement = hostinger::Client::connect("token")?.statement(BILLING_PERIOD, Timestamp::UNIX_EPOCH).await;
        assert_eq!((statement.charges.len(), statement.subscriptions.len(), gaps(&statement)), (0, 1, [1, 0]), "no charge is not a charge of zero: {statement}");
        Ok(())
    })
}

#[test]
fn digitalocean_leaves_out_the_days_before_its_first_insight() -> Outcome {
    online(Answers(digitalocean), async |_| {
        let statement = digitalocean::Client::connect("token")?.statement(date(2025, 11, 1)..date(2025, 12, 2), Timestamp::UNIX_EPOCH).await;
        assert_eq!((billed(&statement.charges), gaps(&statement)), (priced(&[(date(2025, 12, 1), Usage, "0.31")])?, [1, 0]), "{statement}");
        Ok(())
    })
}

#[test]
fn aws_names_every_charge_it_could_not_read() -> Outcome {
    let first = Charge { service_name: Some(COMPUTE.to_owned()), region_id: Some("eu-central-1".to_owned()), ..dollars(date(2026, 11, 1), "10.40")? };
    assert_complete_or_reported(aws, &async |address: &str| Ok(aws_account(address).await), "123456789012", &first, &AWS_CHARGES)
}

#[rstest]
#[case::that_the_account_never_enabled("AccessDeniedException")]
#[case::that_fail_to_load("DataUnavailableException")]
fn aws_bills_by_region_in_place_of_resources(#[case] code: &'static str) -> Outcome {
    online(WithoutResources(code), async |internet| {
        let statement = aws_account(&internet.address).await.statement(BILLING_PERIOD, "2026-12-05T00:00:00Z".parse()?).await;
        assert_eq!((billed(&statement.charges), gaps(&statement)), (priced(&AWS_CHARGES)?, [1, 0]), "the detail is missing, the charges are not: {statement}");
        Ok(())
    })
}

#[test]
fn aws_names_the_resources_of_the_last_14_days() -> Outcome {
    online(Answers(aws), async |internet| {
        let statement = aws_account(&internet.address).await.statement(BILLING_PERIOD, "2026-12-05T00:00:00Z".parse()?).await;
        let named = statement.charges.iter().filter_map(|charge| Some((charge.period_start, charge.resource_id.as_deref()?)));
        assert_eq!(named.collect::<Vec<_>>(), [(date(2026, 11, 22), "i-1")]);
        Ok(())
    })
}

#[test]
fn a_statement_keeps_the_charges_of_its_period_and_the_accounts_that_pay_them() -> Outcome {
    online(Answers(google), async |_| {
        let statement = Moved.statement(BILLING_PERIOD, Timestamp::UNIX_EPOCH).await;
        let days = statement.charges.iter().map(|charge| charge.period_start).collect::<Vec<_>>();
        assert_eq!((days, statement.gaps), (vec![date(2026, 11, 1), date(2026, 11, 2)], BTreeSet::new()));
        assert_eq!(statement.billing_account_ids, BTreeSet::from(["1", "2"].map(str::to_owned)), "the project moved between them, and nothing is missing");
        Ok(())
    })
}

#[test]
fn a_period_without_a_day_asks_nobody() -> Outcome {
    online(Answers(digitalocean), async |internet| {
        let statement = digitalocean::Client::connect("token")?.statement(BILLING_PERIOD.end..BILLING_PERIOD.start, Timestamp::UNIX_EPOCH).await;
        assert_eq!((statement.charges, statement.gaps, internet.connections()), (Vec::new(), BTreeSet::new(), 0));
        Ok(())
    })
}
