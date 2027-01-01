use core::ops::Range;
use std::collections::BTreeSet;

use futures::{FutureExt, StreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use jiff::civil::{Date, date};
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::{Location, Provider, ProviderError, hostinger, http::parse};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Outcome, Request, Shelf, Suppliers, accounts, online, reply};
use zirbana_costs::Gap;
use zirbana_costs::charges::ChargeCategory::{self, Adjustment, Credit, Purchase, Tax, Usage};
use zirbana_costs::charges::{Billing, Charge, google::Export};
use zirbana_costs::rates::Currency;

// --- [VALUES] --------------------------------------------------------------------------

const BILLING_PERIOD: Range<Date> = date(2026, 11, 1)..date(2026, 12, 5);
const TODAY: Timestamp = Timestamp::constant(1_796_428_800, 0);
const EXPORT: &str = "shop.billing.gcp_billing_export_resource_v1_1";

const AWS_COSTS: [(&str, ChargeCategory, &str, &str); 9] = [
    ("2026-11-01", Usage, "10.40", "Usage"),
    ("2026-11-01", Credit, "-10.40", "Credit"),
    ("2026-11-01", Tax, "2.18", "Tax"),
    ("2026-11-02", Purchase, "29", "Support"),
    ("2026-11-21", Usage, "0.05", "Usage"),
    ("2026-11-22", Usage, "0.52", "SavingsPlanCoveredUsage"),
    ("2026-11-23", Usage, "-0.52", "SavingsPlanNegation"),
    ("2026-11-24", Adjustment, "-0.03", "EdpDiscount"),
    ("2026-12-01", Purchase, "100", "Fee"),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Moved;

impl Billing for Moved {
    fn charges(&self, _: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        let days = [(date(2026, 11, 2), "2"), (date(2026, 11, 1), "1")];
        let charge = |(period_start, account): (Date, &str)| Ok(Charge { period_start, billed_cost: Decimal::ONE, billing_currency: Currency::USD, billing_account_id: Some(account.to_owned()), .. });
        stream::iter(days.map(charge)).boxed()
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn aws_charges() -> Vec<(&'static str, ChargeCategory, &'static str)> { AWS_COSTS.into_iter().map(|(day, category, cost, _)| (day, category, cost)).collect() }

fn aws(request: &Request<Bytes>) -> Option<Value> {
    if request.body().starts_with(b"Action=GetCallerIdentity") {
        return Some(json!("<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"));
    }
    let body = parse::<Value>(request.body()).ok()?;
    let text = |place: &str| body.pointer(place).and_then(Value::as_str);
    let period = Some(text("/TimePeriod/Start")?..text("/TimePeriod/End")?).filter(|period| !period.is_empty())?;
    let dimension = text("/GroupBy/1/Key")?;
    let is_asked = |(day, .., record_type): &(&str, ChargeCategory, &str, &str)| {
        let names = |place: &str| Some(body.pointer(place)?.as_array()?.iter().any(|kind| kind == record_type));
        period.contains(day) && names("/Filter/And/1/Dimensions/Values").unwrap_or(true) && names("/Filter/And/1/Not/Dimensions/Values") != Some(true)
    };
    let page = text("/NextPageToken").map_or(Some(0), |token| token.parse::<usize>().ok())?;
    let mut rows = AWS_COSTS.into_iter().filter(is_asked).skip(page);
    let days = rows.next().map(|(day, _, cost, record_type)| {
        let metrics = json!({ "UnblendedCost": { "Amount": cost, "Unit": "USD" }, "UsageQuantity": { "Amount": "1", "Unit": "N/A" } });
        let detail = match (dimension, record_type) {
            ("RECORD_TYPE", _) => record_type,
            ("RESOURCE_ID", "SavingsPlanNegation") => "NoResourceId",
            ("RESOURCE_ID", _) => "i-1",
            _ => "NoRegion",
        };
        json!({ "TimePeriod": { "Start": day, "End": "2026-12-05" }, "Groups": [{ "Keys": ["Amazon Elastic Compute Cloud - Compute", detail], "Metrics": metrics }], "Estimated": false })
    });
    Some(json!({ "ResultsByTime": days.into_iter().collect::<Value>(), "NextPageToken": rows.next().map(|_| (page + 1).to_string()) }))
}

fn aws_without_resources() -> Box<dyn Cloud> {
    let refused = |request: &Request<Bytes>| {
        let is_detailed = request.headers().get("x-amz-target").is_some_and(|target| target.as_bytes().ends_with(b"WithResources"));
        is_detailed.then(|| reply(StatusCode::BAD_REQUEST, json!({ "__type": "AccessDeniedException" }).to_string()))
    };
    Box::new(Answers(aws).answering(usize::MAX, refused))
}

fn azure(request: &Request<Bytes>) -> Option<Value> {
    const DISK: &str = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data";
    const NEXT: &str = "https://management.azure.com/subscriptions/prod/providers/Microsoft.CostManagement/query?api-version=2026-06-01&$skiptoken=2";
    let columns = ["PreTaxCost", "UsageDate", "ResourceId", "ChargeType", "Currency"].map(|name| json!({ "name": name }));
    let (rows, next) = if request.uri().query()?.contains("skiptoken") {
        (json!([[2.5, 20_261_103, "", "Tax", "USD"], [-1, 20_261_103, "", "Refund", "USD"], [-0.5, 20_261_103, "", "Credit", "USD"]]), None)
    } else {
        (json!([[0.009_865_586_851_323_632, 20_261_101, DISK, "Usage", "USD"], [1.8e2, 20_261_102, "", "Purchase", "USD"]]), Some(NEXT))
    };
    Some(json!({ "properties": { "columns": columns, "rows": rows, "nextLink": next } }))
}

fn digitalocean(request: &Request<Bytes>) -> Option<Value> {
    let page = |day: &str, amount: &str, pages: u64| Some(json!({ "data_points": [{ "start_date": day, "total_amount": amount }], "total_items": pages, "total_pages": pages, "current_page": 1 }));
    match (request.uri().path(), request.uri().query().is_some_and(|query| query.ends_with("page=2"))) {
        ("/v2/account", _) => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        ("/v2/customers/my/balance", _) => Some(json!({ "month_to_date_balance": "23.44", "account_balance": "12.23", "month_to_date_usage": "11.21", "generated_at": "2026-12-05T15:09:21Z" })),
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", false) => page("2026-11-01", "0.86", 2),
        ("/v2/billing/my/insights/2026-11-01/2026-12-01", true) => page("2026-12-01", "2.57", 2),
        ("/v2/billing/my/insights/2026-12-02/2026-12-04", _) => page("2026-12-02", "-0.43", 1),
        ("/v2/billing/my/insights/2025-12-01/2025-12-01", _) => page("2025-12-01", "0.31", 1),
        _ => None,
    }
}

fn google(request: &Request<Bytes>) -> Option<Value> {
    let row = |day: &str, category: &str, cost: &str, project: Option<&str>| {
        let charge = json!({ "chargePeriodStart": day, "chargeCategory": category, "billedCost": cost, "billingCurrency": "USD", "subAccountId": project });
        json!({ "f": [{ "v": charge.to_string() }] })
    };
    match (request.uri().path(), request.uri().query().is_some_and(|query| query.contains("pageToken=2"))) {
        ("/v1/projects/shop/billingInfo", _) => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        ("/bigquery/v2/projects/shop/jobs", _) => {
            let body = parse::<Value>(request.body()).ok()?;
            let (query, parameters) = (body.pointer("/configuration/query/query")?.as_str()?, body.pointer("/configuration/query/queryParameters")?.as_array()?);
            let stated = |name: &str| parameters.iter().find(|parameter| parameter.get("name").is_some_and(|stated| stated == name))?.pointer("/parameterValue/value")?.as_str();
            let is_bounded = ["project", "first_day", "end_day"].map(stated) == [Some("shop"), Some("2026-11-01"), Some("2026-12-05")];
            let is_detailed = ["_PARTITIONTIME >= ", "COALESCE(resource.global_name, resource.name)"].iter().all(|part| query.contains(part));
            (is_bounded && is_detailed).then(|| json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "status": { "state": "RUNNING" } }))
        }
        ("/bigquery/v2/projects/shop/queries/export", false) => {
            let rows =
                [row("2026-11-01", "Usage", "1.10", Some("shop")), row("2026-11-01", "Credit", "-1.10", Some("shop")), row("2026-11-01", "Usage", "29", None), row("2026-11-02", "Usage", "29", None)];
            Some(json!({ "jobComplete": true, "rows": rows, "pageToken": "2" }))
        }
        ("/bigquery/v2/projects/shop/queries/export", true) => Some(json!({ "jobComplete": true, "rows": [row("2026-11-02", "Tax", "0.19", Some("shop"))], "pageToken": "" })),
        _ => None,
    }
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

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::aws(Provider::Aws, Box::new(Answers(aws)), &["123456789012"], aws_charges())]
#[case::aws_without_a_right_to_resources(Provider::Aws, aws_without_resources(), &["123456789012"], aws_charges(), 1)]
#[case::azure(
    Provider::Azure,
    Box::new(Answers(azure)),
    &["prod"],
    vec![("2026-11-01", Usage, "0.009865586851323632"), ("2026-11-02", Purchase, "180"), ("2026-11-03", Tax, "2.5"), ("2026-11-03", Adjustment, "-1"), ("2026-11-03", Credit, "-0.5")]
)]
#[case::digitalocean(Provider::Digitalocean, Box::new(Answers(digitalocean)), &["1"], vec![("2026-11-01", Usage, "0.86"), ("2026-12-01", Usage, "2.57"), ("2026-12-02", Usage, "-0.43")])]
#[case::digitalocean_before_its_first_insight(Provider::Digitalocean, Box::new(Answers(digitalocean)), &["1"], vec![("2025-12-01", Usage, "0.31")], 1, date(2025, 11, 1)..date(2025, 12, 2))]
#[case::google_beside_support_that_no_project_pays(
    Provider::Google,
    Box::new(Answers(google)),
    &["billingAccounts/1"],
    vec![("2026-11-01", Usage, "1.10"), ("2026-11-01", Credit, "-1.10"), ("2026-11-02", Tax, "0.19")],
    1
)]
#[case::google_without_the_name_of_its_export(Provider::Google, Box::new(Answers(google)), &["billingAccounts/1"], vec![], 1, _, None)]
#[case::google_with_an_export_of_other_columns(Provider::Google, Box::new(Answers(google)), &["billingAccounts/1"], vec![], 1, _, Some("shop.billing.gcp_billing_export_focus_1"))]
#[case::hostinger(Provider::Hostinger, Box::new(Shelf::hostinger(|_| ())), &[], vec![], 1)]
fn a_statement_has_every_charge_of_its_period_once_or_names_what_it_lacks(
    #[case] provider: Provider,
    #[case] cloud: Box<dyn Cloud>,
    #[case] payers: &[&str],
    #[case] want: Vec<(&str, ChargeCategory, &str)>,
    #[case(default(0))] unreported: usize,
    #[case(default(BILLING_PERIOD))] period: Range<Date>,
    #[case(default(Some(EXPORT)))] export: Option<&str>,
) -> Outcome {
    let want = want.into_iter().map(|(day, category, cost)| Ok((day.parse()?, category, cost.parse()?))).collect::<Outcome<Vec<(Date, ChargeCategory, Decimal)>>>()?;
    online(Suppliers([("", cloud)]), async |internet| {
        let account = open(provider, export, internet).await?;
        let read = async || {
            let statement = account.statement(period.clone(), TODAY).await;
            (statement.charges.iter().map(|charge| (charge.period_start, charge.category, charge.billed_cost)).collect::<Vec<_>>(), statement)
        };
        let (charges, whole) = read().await;
        assert_eq!((&charges, whole.gaps.iter().map(Gap::is_unread).collect::<Vec<_>>()), (&want, vec![false; unreported]), "{whole}");
        assert_eq!(whole.billing_account_ids.iter().collect::<Vec<_>>(), payers, "who pays");
        assert_eq!(whole.subscriptions.len(), usize::from(provider == Provider::Hostinger), "{whole}");
        let billing = internet.sweep(async |line| {
            let (charges, statement) = line.during(read()).await;
            assert!(statement.gaps.iter().any(Gap::is_unread) || charges == want, "{line}: charges are missing and nothing says so: {statement}");
            Ok(())
        });
        billing.await
    })
}

#[rstest]
#[case::aws(Provider::Aws, aws)]
#[case::azure(Provider::Azure, azure)]
#[case::digitalocean(Provider::Digitalocean, digitalocean)]
fn the_first_day_of_a_month_begins_without_charges_and_without_a_gap(#[case] provider: Provider, #[case] supplier: fn(&Request<Bytes>) -> Option<Value>) -> Outcome {
    online(Answers(supplier), async |internet| {
        let statement = open(provider, None, internet).await?.statement(BILLING_PERIOD.start..BILLING_PERIOD.start, TODAY).await;
        assert_eq!((statement.charges, statement.gaps), (Vec::new(), BTreeSet::new()));
        Ok(())
    })
}

#[rstest]
#[case::aws_by_the_resources_of_the_last_14_days(Provider::Aws, aws, |charge: &Charge| charge.resource_id.clone(), (date(2026, 11, 22), "i-1"))]
#[case::azure_by_the_resource_group(Provider::Azure, azure, |charge: &Charge| charge.resource_group.clone(), (date(2026, 11, 1), "shop"))]
fn a_charge_names_what_it_pays_for(
    #[case] provider: Provider,
    #[case] supplier: fn(&Request<Bytes>) -> Option<Value>,
    #[case] name: fn(&Charge) -> Option<String>,
    #[case] (day, want): (Date, &str),
) -> Outcome {
    online(Answers(supplier), async |internet| {
        let statement = open(provider, None, internet).await?.statement(BILLING_PERIOD, TODAY).await;
        let named = statement.charges.iter().filter_map(|charge| Some((charge.period_start, name(charge)?)));
        assert_eq!(named.collect::<Vec<_>>(), [(day, want.to_owned())]);
        Ok(())
    })
}

#[test]
fn a_statement_goes_by_the_day_and_names_every_account_a_project_moved_between() -> Outcome {
    let statement = Moved.statement(BILLING_PERIOD, TODAY).now_or_never().ok_or("it waits for nothing")?;
    assert_eq!(statement.charges.iter().map(|charge| charge.period_start).collect::<Vec<_>>(), [date(2026, 11, 1), date(2026, 11, 2)]);
    assert_eq!(statement.billing_account_ids, BTreeSet::from(["1", "2"].map(str::to_owned)));
    Ok(())
}
