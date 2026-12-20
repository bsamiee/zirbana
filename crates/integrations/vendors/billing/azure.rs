use core::ops::Range;

use azure_core::http::headers::CONTENT_TYPE;
use azure_core::http::{Method, Request, StatusCode};
use itertools::Itertools;
use jiff::civil::{Date, Time};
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

#[derive(Clone, Copy, Deserialize)]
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
    let value = |wanted: fn(Field) -> bool| columns.iter().zip(row).filter(|(column, _)| wanted(column.name)).map(|(_, value)| value).exactly_one().ok();
    let date = match value(|field| matches!(field, Field::UsageDate))? {
        Value::String(date) => date.parse().ok(),
        Value::Number(date) => Date::strptime("%Y%m%d", date.to_string()).ok(),
        _ => None,
    }?;
    let currency = value(|field| matches!(field, Field::Currency))?.as_str()?.to_owned();
    let amount = value(|field| matches!(field, Field::PreTaxCost)).or_else(|| value(|field| matches!(field, Field::Cost)))?.as_number()?.to_string();
    let amount = amount.parse().or_else(|_| Decimal::from_scientific(&amount)).ok()?;
    Some(DailyCharge {
        date,
        currency,
        amount,
        region: None,
        meter: value(|field| matches!(field, Field::MeterId)).and_then(Value::as_str).map(str::to_owned),
        resource: value(|field| matches!(field, Field::ResourceId)).and_then(Value::as_str).map(str::to_owned),
        group: None,
        estimated: false,
    })
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn observe(manager: &ResourceManager, subscription: &str, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let provider = Provider::Azure;
    let first = resource(subscription, &["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "type": "ActualCost",
        "timeframe": "Custom",
        "timePeriod": {
            "from": format!("{}Z", dates.start.to_datetime(Time::MIN)),
            "to": format!("{}Z", dates.end.yesterday().map_err(sdk(provider, "form the inclusive billing date range"))?.to_datetime(Time::MAX)),
        },
        "dataset": {
            "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" } },
            "granularity": "Daily",
            "grouping": (["ResourceId", "MeterId"].map(|name| serde_json::json!({ "type": "Dimension", "name": name }))),
        },
    }))
    .map_err(sdk(provider, "encode the Cost Management query"))?;
    let pages = collect_pages(provider, first.clone(), async |current: azure_core::http::Url| {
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
            .map(|(index, row)| charge(&answer.columns, row).ok_or_else(|| format!("Azure Cost Management omitted a required value in row {} at {current}", index + 1)))
            .collect();
        let next = answer.next_link.map(|next| match current.join(&next) {
            Ok(url) if url.origin() == first.origin() && url.path().eq_ignore_ascii_case(first.path()) => Ok(url),
            _ => Err("Azure Cost Management returned a continuation outside the billing scope".to_owned()),
        });
        Ok((rows, next.transpose()))
    })
    .await;
    Ok(Bill::Azure { subscription: subscription.to_owned(), usage: Usage::new(dates, pages) })
}
