use core::ops::Range;

use async_trait::async_trait;
use azure_core::http::{Method, Request, StatusCode, Url};
use backon::{ExponentialBuilder, Retryable};
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana_accounts::azure::{Client, Subscription, resource_url};
use zirbana_accounts::http::{continuation, gather, pages, parse};
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Charge, ChargeCategory, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    properties: Page,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    columns: Vec<Column>,
    rows: Vec<Value>,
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
    UsageQuantity,
    ChargeType,
    ResourceId,
    MeterId,
    #[serde(other)]
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Subscription {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let first = self.client.resolve_url(resource_url(&self.id, &["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?)?;
        let last = period.end.yesterday().map_err(ProviderError::sdk(PROVIDER, "form the inclusive billing period"))?;
        let payload = json!({
            "type": "ActualCost",
            "timeframe": "Custom",
            "timePeriod": { "from": format!("{}T00:00:00Z", period.start), "to": format!("{last}T23:59:59Z") },
            "dataset": {
                "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" }, "quantity": { "name": "UsageQuantity", "function": "Sum" } },
                "granularity": "Daily",
                "grouping": (["ResourceId", "MeterId", "ChargeType"].map(|name| json!({ "type": "Dimension", "name": name }))),
            },
        });
        let read = async |current: Url| {
            let page = async || read_page(&self.client, &payload, current.clone()).await;
            let limited = |error: &ProviderError| error.status() == Some(reqwest::StatusCode::TOO_MANY_REQUESTS);
            page.retry(ExponentialBuilder::default().with_jitter()).when(limited).adjust(|error, proposed| proposed.map(|delay| error.retry_after().unwrap_or(delay))).await
        };
        let (read, failure) = gather(pages(PROVIDER, first, read)).await;
        Ok(Statement::new(PROVIDER, Some(self.id.clone()), period, read.into_iter().flatten().chain(failure.map(|error| Err(error.to_string())))))
    }
}

async fn read_page(client: &Client, payload: &Value, current: Url) -> Result<(Vec<Result<Charge, String>>, Result<Option<Url>, ProviderError>), ProviderError> {
    let address = current.clone();
    let mut request = Request::new(current, Method::Post);
    request.set_json(payload).map_err(ProviderError::sdk(PROVIDER, "encode the Cost Management query"))?;
    let response = client.send(request).await?;
    if response.status() == StatusCode::NoContent {
        return Ok((Vec::new(), Ok(None)));
    }
    let answer = parse::<Answer>(response.body().as_ref()).map_err(ProviderError::sdk(PROVIDER, "decode Cost Management usage"))?.properties;
    let rows = answer
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| row.as_array().and_then(|row| charge(&answer.columns, row)).ok_or_else(|| format!("Azure Cost Management returned an invalid or incomplete row {}", index + 1)))
        .collect();
    Ok((rows, continuation(PROVIDER, &address, answer.next_link.as_deref().unwrap_or_default(), str::eq_ignore_ascii_case)))
}

fn charge(columns: &[Column], row: &[Value]) -> Option<Charge> {
    (columns.len() == row.len()).then_some(())?;
    let value = |wanted: Field| columns.iter().zip(row).filter(|(column, _)| column.name == wanted).map(|(_, value)| value).at_most_one().ok();
    let period_start = match value(Field::UsageDate)?? {
        Value::String(date) => date.parse().ok(),
        Value::Number(date) => Date::strptime("%Y%m%d", date.to_string()).ok(),
        _ => None,
    }?;
    let billing_currency = value(Field::Currency)??.as_str().filter(|text| !text.trim().is_empty())?.to_owned();
    let amount = |field: Field| value(field)?.filter(|value| value.is_number()).map(<Decimal as Deserialize>::deserialize).transpose().ok();
    let billed_cost = amount(Field::PreTaxCost)?.or(amount(Field::Cost)?)?;
    let text = |field: Field| Some(value(field)?.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned));
    let resource_id = text(Field::ResourceId)?;
    let resource_group = resource_id.as_deref().and_then(|id| {
        let mut segments = id.split('/').skip(3);
        (segments.next()?.eq_ignore_ascii_case("resourceGroups")).then(|| segments.next().map(str::to_owned)).flatten()
    });
    Some(Charge {
        category: match text(Field::ChargeType)?.as_deref() {
            Some("Purchase") => ChargeCategory::Purchase,
            Some("Tax") => ChargeCategory::Tax,
            Some("Refund" | "RoundingAdjustment") => ChargeCategory::Adjustment,
            _ => ChargeCategory::Usage,
        },
        quantity: amount(Field::UsageQuantity)?,
        sku_id: text(Field::MeterId)?,
        resource_id,
        resource_group,
        ..Charge::new(period_start, billed_cost, billing_currency)
    })
}
