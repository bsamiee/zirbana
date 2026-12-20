use core::ops::Range;

use azure_core::http::headers::CONTENT_TYPE;
use azure_core::http::{Method, Request, StatusCode, Url};
use itertools::Itertools;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_document::wire::read;

use super::{Bill, DailyCharge, Usage};
use crate::account::Provider;
use crate::azure::{ResourceManager, resource};
use crate::error::{VendorsError, sdk};
use crate::http::collect_pages;

// --- [MODELS] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    properties: Page,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct Column {
    name: Field,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
enum Field {
    UsageDate,
    PreTaxCost,
    Cost,
    Currency,
    ResourceId,
    MeterId,
    #[serde(other)]
    Other,
}

fn charge(columns: &[Column], row: &[Value]) -> Option<DailyCharge> {
    (columns.len() == row.len()).then_some(())?;
    let value = |wanted: Field| columns.iter().zip(row).filter(|(column, _)| column.name == wanted).map(|(_, value)| value).at_most_one().ok();
    let date = match value(Field::UsageDate)?? {
        Value::String(date) => date.parse().ok(),
        Value::Number(date) => Date::strptime("%Y%m%d", date.to_string()).ok(),
        _ => None,
    }?;
    let currency = value(Field::Currency)??.as_str().filter(|text| !text.trim().is_empty())?.to_owned();
    let (pretax, cost) = (value(Field::PreTaxCost)?, value(Field::Cost)?);
    let amount = pretax.and_then(Value::as_number).or_else(|| cost.and_then(Value::as_number))?.to_string();
    let amount = amount.parse().or_else(|_| Decimal::from_scientific(&amount)).ok()?;
    let text = |field: Field| Some(value(field)?.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned));
    Some(DailyCharge { date, currency, amount, region: None, meter: text(Field::MeterId)?, resource: text(Field::ResourceId)?, group: None, estimated: false })
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn observe(manager: &ResourceManager, subscription: &str, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let provider = Provider::Azure;
    let first = resource(subscription, &["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "type": "ActualCost",
        "timeframe": "Custom",
        "timePeriod": {
            "from": format!("{}T00:00:00Z", dates.start),
            "to": format!("{}T23:59:59Z", dates.end.yesterday().map_err(sdk(provider, "form the inclusive billing date range"))?),
        },
        "dataset": {
            "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" } },
            "granularity": "Daily",
            "grouping": (["ResourceId", "MeterId"].map(|name| serde_json::json!({ "type": "Dimension", "name": name }))),
        },
    }))
    .map_err(sdk(provider, "encode the Cost Management query"))?;
    let pages = collect_pages(provider, first.clone(), async |current: Url| {
        let mut request = Request::new(current.clone(), Method::Post);
        request.insert_header(CONTENT_TYPE, "application/json");
        request.set_body(payload.clone());
        let response = manager.send(request).await.map_err(sdk(provider, "read Cost Management usage"))?;
        if response.status() == StatusCode::NoContent {
            return Ok((Vec::new(), Ok(None)));
        }
        let answer = read::<Answer>(response.body().as_ref()).map_err(sdk(provider, "decode Cost Management usage"))?.properties;
        let rows = answer
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| charge(&answer.columns, row).ok_or_else(|| format!("Azure Cost Management returned an invalid or incomplete row {} at {current}", index + 1)))
            .collect();
        let next = answer.next_link.as_deref().map(str::trim).filter(|next| !next.is_empty()).map(|next| match current.join(next) {
            Ok(mut url) if url.origin() == first.origin() && url.username().is_empty() && url.password().is_none() && url.path().eq_ignore_ascii_case(first.path()) => {
                url.set_fragment(None);
                Ok(url)
            }
            _ => Err("Azure Cost Management returned a continuation outside the billing scope".to_owned()),
        });
        Ok((rows, next.transpose()))
    })
    .await;
    Ok(Bill::Azure { subscription: subscription.to_owned(), usage: Usage::new(dates, pages) })
}
