use core::ops::Range;

use async_trait::async_trait;
use azure_core::http::headers::CONTENT_TYPE;
use azure_core::http::{Method, Request, StatusCode, Url};
use itertools::Itertools;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::azure::{Client, resource_url};
use zirbana_accounts::http::{continuation, gather, pages, parse};
use zirbana_accounts::{Provider, ProviderError};

use super::{BillingProvider, Charge, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
    pub subscription: String,
}

#[async_trait]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Azure }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let provider = Provider::Azure;
        let first = self.client.resolve_url(resource_url(&self.subscription, &["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?)?;
        let payload = serde_json::to_vec(&serde_json::json!({
            "type": "ActualCost",
            "timeframe": "Custom",
            "timePeriod": {
                "from": format!("{}T00:00:00Z", period.start),
                "to": format!("{}T23:59:59Z", period.end.yesterday().map_err(ProviderError::sdk(provider, "form the inclusive billing period"))?),
            },
            "dataset": {
                "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" } },
                "granularity": "Daily",
                "grouping": (["ResourceId", "MeterId"].map(|name| serde_json::json!({ "type": "Dimension", "name": name }))),
            },
        }))
        .map_err(ProviderError::sdk(provider, "encode the Cost Management query"))?;
        let pages = pages(provider, first, |current| read_page(&self.client, &payload, current));
        Ok(Statement::new(provider, Some(self.subscription.clone()), period, gather(pages).await))
    }
}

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
    ResourceId,
    MeterId,
    #[serde(other)]
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read_page(client: &Client, payload: &[u8], current: Url) -> Result<(Vec<Result<Charge, String>>, Result<Option<Url>, ProviderError>), ProviderError> {
    let provider = Provider::Azure;
    let address = current.clone();
    let mut request = Request::new(current, Method::Post);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.set_body(payload.to_owned());
    let response = client.send(request).await?;
    if response.status() == StatusCode::NoContent {
        return Ok((Vec::new(), Ok(None)));
    }
    let answer = parse::<Answer>(response.body().as_ref()).map_err(ProviderError::sdk(provider, "decode Cost Management usage"))?.properties;
    let rows = answer
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| row.as_array().and_then(|row| charge(&answer.columns, row)).ok_or_else(|| format!("Azure Cost Management returned an invalid or incomplete row {}", index + 1)))
        .collect();
    Ok((rows, continuation(provider, &address, answer.next_link.as_deref().unwrap_or_default(), str::eq_ignore_ascii_case)))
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
    let (pretax, cost) = (value(Field::PreTaxCost)?, value(Field::Cost)?);
    let amount = pretax.and_then(Value::as_number).or_else(|| cost.and_then(Value::as_number))?.to_string();
    let billed_cost = amount.parse().or_else(|_| Decimal::from_scientific(&amount)).ok()?;
    let text = |field: Field| Some(value(field)?.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned));
    let resource_id = text(Field::ResourceId)?;
    let resource_group = resource_id.as_deref().and_then(|id| {
        let mut segments = id.split('/').skip(3);
        (segments.next()?.eq_ignore_ascii_case("resourceGroups")).then(|| segments.next().map(str::to_owned)).flatten()
    });
    Some(Charge {
        period_start,
        billed_cost,
        billing_currency,
        service_name: None,
        region_id: None,
        sku_id: text(Field::MeterId)?,
        resource_id,
        resource_group,
        sub_account_id: None,
        description: None,
        estimated: false,
    })
}
