use core::ops::Range;
use std::collections::BTreeSet;

use futures::{FutureExt, StreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use jiff::civil::{Date, date};
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, Provider, ProviderError, hostinger};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Outcome, Request, Shelf, Suppliers, accounts, online, reply};
use zirbana_costs::Gap;
use zirbana_costs::charges::ChargeCategory::{Adjustment, Credit, Purchase, Tax, Usage};
use zirbana_costs::charges::google::Export;
use zirbana_costs::charges::{Billing, Charge, ChargeCategory};
use zirbana_costs::rates::Currency;

// --- [VALUES] --------------------------------------------------------------------------

const BILLING_PERIOD: Range<Date> = date(2026, 11, 1)..date(2026, 12, 5);
const TODAY: Timestamp = Timestamp::constant(1_796_428_800, 0);
const COMPUTE: &str = "Amazon Elastic Compute Cloud - Compute";
const EXPORT: &str = "shop.billing.gcp_billing_export_resource_v1_1";

const AWS_COSTS: [([&str; 5], ChargeCategory, &str); 9] = [
    (["2026-11-01", COMPUTE, "eu-central-1", "i-1", "Usage"], Usage, "10.40"),
    (["2026-11-01", COMPUTE, "eu-central-1", "NoResourceId", "Credit"], Credit, "-10.40"),
    (["2026-11-01", "Tax", "NoRegion", "NoResourceId", "Tax"], Tax, "2.18"),
    (["2026-11-02", "AWS Support (Business)", "NoRegion", "NoResourceId", "Support"], Purchase, "29"),
    (["2026-11-21", "Amazon Simple Storage Service", "eu-central-1", "shop", "Usage"], Usage, "0.05"),
    (["2026-11-22", COMPUTE, "eu-central-1", "i-1", "SavingsPlanCoveredUsage"], Usage, "0.52"),
    (["2026-11-23", COMPUTE, "NoRegion", "NoResourceId", "SavingsPlanNegation"], Usage, "-0.52"),
    (["2026-11-24", COMPUTE, "eu-central-1", "NoResourceId", "EdpDiscount"], Adjustment, "-0.03"),
    (["2026-12-01", "AWS Marketplace", "NoRegion", "NoResourceId", "Fee"], Purchase, "100"),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Moved;

impl Billing for Moved {
    fn charges(&self, _: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        let days = [(date(2026, 11, 2), "2"), (date(2026, 11, 1), "1")];
        stream::iter(days.map(|(day, account)| Ok(Charge { billing_account_id: Some(account.to_owned()), ..dollars(day, Decimal::ONE) }))).boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn query_parameter<'request>(request: &'request Request<Bytes>, name: &str) -> Option<&'request str> {
    request.uri().query()?.split('&').filter_map(|pair| pair.split_once('=')).find_map(|(key, value)| (key == name).then_some(value))
}

fn billed(charges: &[Charge]) -> Vec<(String, ChargeCategory, Decimal)> { charges.iter().map(|charge| (charge.period_start.to_string(), charge.category, charge.billed_cost)).collect() }

fn priced(want: &[(&str, ChargeCategory, &str)]) -> Outcome<Vec<(String, ChargeCategory, Decimal)>> {
    want.iter().map(|&(day, category, cost)| Ok((day.to_owned(), category, cost.parse()?))).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn aws_charges() -> Vec<(&'static str, ChargeCategory, &'static str)> { AWS_COSTS.into_iter().map(|([day, ..], category, cost)| (day, category, cost)).collect() }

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
    let charge = json!({
        "chargePeriodStart": day,
        "chargeCategory": category,
        "billedCost": cost,
        "billingCurrency": "USD",
        "consumedQuantity": "1",
        "consumedUnit": "hour",
        "chargeDescription": "Core",
        "subAccountId": project,
        "billingAccountId": "billingAccounts/1",
    });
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

fn aws(request: &Request<Bytes>) -> Option<Value> {
    if request.body().starts_with(b"Action=GetCallerIdentity") {
        return Some(json!("<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"));
    }
    let body = str::from_utf8(request.body()).ok()?.parse::<Value>().ok()?;
    let text = |pointer: &str| body.pointer(pointer).and_then(Value::as_str);
    let record_types = |pointer: &str| Some(body.pointer(pointer)?.as_array()?.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let [included, excluded] = ["/Filter/And/1/Dimensions/Values", "/Filter/And/1/Not/Dimensions/Values"].map(record_types);
    let (period, dimension) = (text("/TimePeriod/Start")?..text("/TimePeriod/End")?, text("/GroupBy/1/Key")?);
    let is_asked = |([day, .., record_type], ..): &([&str; 5], ChargeCategory, &str)| {
        period.contains(day) && included.as_ref().is_none_or(|kinds| kinds.contains(record_type)) && excluded.as_ref().is_none_or(|kinds| !kinds.contains(record_type))
    };
    let page = text("/NextPageToken").map_or(Some(0), |token| token.parse::<usize>().ok())?;
    let mut rows = AWS_COSTS.into_iter().filter(is_asked).skip(page);
    let days = rows.next().map(|([day, service, region, resource, record_type], _, cost)| {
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

fn aws_without_resources(code: &'static str) -> Box<dyn Cloud> {
    let refused = move |request: &Request<Bytes>| {
        let is_detailed = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"WithResources"));
        is_detailed.then(|| reply(StatusCode::BAD_REQUEST, json!({ "__type": code }).to_string()))
    };
    Box::new(Answers(aws).answering(usize::MAX, refused))
}

async fn open(provider: Provider, export: Option<&str>, internet: &Internet) -> Outcome<Box<dyn Billing>> {
    Ok(match provider {
        Provider::Aws => Box::new(accounts::aws(internet, "us-east-1").await),
        Provider::Azure => Box::new(accounts::azure(None, None)?),
        Provider::Digitalocean => Box::new(accounts::digitalocean(None)?),
        Provider::Hostinger => Box::new(hostinger::Client::connect("token")?),
        _ => Box::new(Export { project: accounts::google("shop", Location::default())?, table: export.map(str::to_owned) }),
    })
}

const fn dollars(period_start: Date, billed_cost: Decimal) -> Charge { Charge { period_start, billed_cost, billing_currency: Currency::USD, .. } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::aws(
    Provider::Aws,
    aws,
    "123456789012",
    Charge { service_name: Some(COMPUTE.to_owned()), region_id: Some("eu-central-1".to_owned()), ..dollars(date(2026, 11, 1), Decimal::new(104, 1)) },
    aws_charges()
)]
#[case::azure(
    Provider::Azure,
    azure,
    "prod",
    Charge {
        resource_id: Some("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data".to_owned()),
        resource_group: Some("shop".to_owned()),
        ..dollars(date(2026, 11, 1), Decimal::new(9_865_586_851_323_632, 18))
    },
    vec![("2026-11-01", Usage, "0.009865586851323632"), ("2026-11-02", Purchase, "180"), ("2026-11-03", Tax, "2.5"), ("2026-11-03", Adjustment, "-1"), ("2026-11-03", Credit, "-0.5")]
)]
#[case::digitalocean(
    Provider::Digitalocean,
    digitalocean,
    "1",
    Charge {
        region_id: Some("nyc3".to_owned()),
        sku_id: Some("1-DO-DROP-0109".to_owned()),
        sub_account_id: Some("do:team:1".to_owned()),
        description: Some("web (c-2-4GiB)".to_owned()),
        estimated: true,
        ..dollars(date(2026, 11, 1), Decimal::new(86, 2))
    },
    vec![("2026-11-01", Usage, "0.86"), ("2026-12-01", Usage, "2.57"), ("2026-12-02", Usage, "-0.43")]
)]
#[case::google(
    Provider::Google,
    google,
    "billingAccounts/1",
    Charge {
        billing_account_id: Some("billingAccounts/1".to_owned()),
        quantity: Some(Decimal::ONE),
        unit: Some("hour".to_owned()),
        sub_account_id: Some("shop".to_owned()),
        description: Some("Core".to_owned()),
        ..dollars(date(2026, 11, 1), Decimal::new(110, 2))
    },
    vec![("2026-11-01", Usage, "1.10"), ("2026-11-01", Credit, "-1.10"), ("2026-11-02", Tax, "0.19")]
)]
fn a_statement_has_every_charge_of_its_period_or_names_what_it_lacks(
    #[case] provider: Provider,
    #[case] supplier: fn(&Request<Bytes>) -> Option<Value>,
    #[case] payer: &str,
    #[case] first: Charge,
    #[case] want: Vec<(&str, ChargeCategory, &str)>,
) -> Outcome {
    let want = priced(&want)?;
    online(Answers(supplier), async |internet| {
        let account = open(provider, Some(EXPORT), internet).await?;
        let whole = account.statement(BILLING_PERIOD, TODAY).await;
        assert_eq!((billed(&whole.charges), whole.gaps), (want.clone(), BTreeSet::new()), "every charge of the period, once");
        assert_eq!((whole.charges.first(), whole.billing_account_ids), (Some(&first), BTreeSet::from([payer.to_owned()])), "what the supplier says about a charge, and who pays");
        let billing = internet.sweep(async |line| {
            let statement = line.during(account.statement(BILLING_PERIOD, TODAY)).await;
            assert!(statement.gaps.iter().any(Gap::is_unread) || billed(&statement.charges) == want, "{line}: charges are missing and nothing says so: {statement:?}");
            Ok(())
        });
        billing.await
    })
}

#[rstest]
#[case::aws_without_a_right_to_resources(Provider::Aws, aws_without_resources("AccessDeniedException"), BILLING_PERIOD, aws_charges())]
#[case::aws_without_resources_to_load(Provider::Aws, aws_without_resources("DataUnavailableException"), BILLING_PERIOD, aws_charges())]
#[case::digitalocean_before_its_first_insight(Provider::Digitalocean, Box::new(Answers(digitalocean)), date(2025, 11, 1)..date(2025, 12, 2), vec![("2025-12-01", Usage, "0.31")])]
#[case::google_support_that_no_project_pays(Provider::Google, Box::new(Answers(google_with_support)), BILLING_PERIOD, vec![("2026-11-01", Usage, "1.10")])]
#[case::google_export_that_nobody_named(Provider::Google, Box::new(Answers(google)), BILLING_PERIOD, vec![], None)]
#[case::google_export_with_other_columns(Provider::Google, Box::new(Answers(google)), BILLING_PERIOD, vec![], Some("shop.billing.gcp_billing_export_focus_1"))]
#[case::hostinger(Provider::Hostinger, Box::new(Shelf::hostinger(|_| ())), BILLING_PERIOD, vec![])]
fn a_statement_leaves_out_once_what_its_supplier_never_reports(
    #[case] provider: Provider,
    #[case] cloud: Box<dyn Cloud>,
    #[case] period: Range<Date>,
    #[case] want: Vec<(&str, ChargeCategory, &str)>,
    #[case(default(Some(EXPORT)))] export: Option<&str>,
) -> Outcome {
    let want = priced(&want)?;
    online(Suppliers([("", cloud)]), async |internet| {
        let statement = open(provider, export, internet).await?.statement(period, TODAY).await;
        let gaps = statement.gaps.iter().map(Gap::is_unread).collect::<Vec<_>>();
        assert_eq!((billed(&statement.charges), gaps), (want, vec![false]), "{statement}");
        assert_eq!(statement.subscriptions.len(), usize::from(provider == Provider::Hostinger), "{statement}");
        Ok(())
    })
}

#[rstest]
#[case::aws(Provider::Aws, aws)]
#[case::azure(Provider::Azure, azure)]
#[case::digitalocean(Provider::Digitalocean, digitalocean)]
fn a_period_without_a_day_has_no_charges(#[case] provider: Provider, #[case] supplier: fn(&Request<Bytes>) -> Option<Value>) -> Outcome {
    online(Answers(supplier), async |internet| {
        let statement = open(provider, None, internet).await?.statement(BILLING_PERIOD.start..BILLING_PERIOD.start, TODAY).await;
        assert_eq!((statement.charges, statement.gaps), (vec![], BTreeSet::new()), "no day is left out either");
        Ok(())
    })
}

#[test]
fn aws_names_the_resources_of_the_last_14_days() -> Outcome {
    online(Answers(aws), async |internet| {
        let statement = open(Provider::Aws, None, internet).await?.statement(BILLING_PERIOD, TODAY).await;
        let named = statement.charges.iter().filter_map(|charge| Some((charge.period_start, charge.resource_id.as_deref()?)));
        assert_eq!(named.collect::<Vec<_>>(), [(date(2026, 11, 22), "i-1")]);
        Ok(())
    })
}

#[test]
fn a_statement_goes_by_the_day_and_names_every_account_that_pays() -> Outcome {
    let statement = Moved.statement(BILLING_PERIOD, TODAY).now_or_never().ok_or("it waits for nothing")?;
    let days = statement.charges.iter().map(|charge| charge.period_start).collect::<Vec<_>>();
    assert_eq!((days, statement.gaps), (vec![date(2026, 11, 1), date(2026, 11, 2)], BTreeSet::new()));
    assert_eq!(statement.billing_account_ids, BTreeSet::from(["1", "2"].map(str::to_owned)), "the project moved between them");
    Ok(())
}
