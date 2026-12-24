use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use jiff::civil::Date;
use reqwest::{StatusCode, Url};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde::de::value::MapDeserializer;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use zirbana_accounts::azure::{Client, Subscription, resource_url};
use zirbana_accounts::http::{continuation, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Charge, ChargeCategory, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    properties: Page,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    columns: Vec<Column>,
    rows: Vec<Vec<Box<RawValue>>>,
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct Column {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Row {
    usage_date: Value,
    #[serde(alias = "Cost")]
    pre_tax_cost: Amount,
    currency: String,
    usage_quantity: Option<Amount>,
    charge_type: Option<String>,
    resource_id: Option<String>,
    meter_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(try_from = "Box<RawValue>")]
struct Amount(Decimal);

impl TryFrom<Box<RawValue>> for Amount {
    type Error = rust_decimal::Error;

    fn try_from(stated: Box<RawValue>) -> Result<Self, Self::Error> {
        let digits = stated.get().trim_matches('"');
        digits.parse().or_else(|_| Decimal::from_scientific(digits)).map(Self)
    }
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
            let limited = |error: &ProviderError| error.status().is_some_and(|status| status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error());
            let page = page.retry(ExponentialBuilder::default().with_jitter()).when(limited).adjust(|error, proposed| proposed.map(|delay| error.retry_after().unwrap_or(delay))).await?;
            let next = continuation(PROVIDER, &current, page.next_link.as_deref().unwrap_or_default(), str::eq_ignore_ascii_case);
            Ok((page.rows.into_iter().map(|row| charge(&page.columns, &row)).collect::<Vec<_>>(), next))
        };
        let charges = pages(PROVIDER, first, read).map_ok(stream::iter).try_flatten().collect::<Vec<_>>().await;
        Ok(Statement::new(PROVIDER, Some(self.id.clone()), period, charges))
    }
}

async fn read_page(client: &Client, payload: &Value, current: Url) -> Result<Page, ProviderError> {
    match client.query(current, payload).await? {
        response if response.status == StatusCode::NO_CONTENT => Ok(Page::default()),
        response => response.decode::<Answer>().map(|answer| answer.properties),
    }
}

fn charge(columns: &[Column], cells: &[Box<RawValue>]) -> Result<Charge, ProviderError> {
    let fields = iter::zip(columns, cells).map(|(column, cell)| (column.name.as_str(), &**cell));
    let row = serde_path_to_error::deserialize::<_, Row>(MapDeserializer::new(fields)).map_err(ProviderError::sdk(PROVIDER, "read a Cost Management row"))?;
    let named = |text: Option<String>| text.filter(|text| !text.is_empty());
    let resource_id = named(row.resource_id);
    let mut segments = resource_id.iter().flat_map(|id| id.split('/').skip(3));
    let resource_group = segments.next().filter(|segment| segment.eq_ignore_ascii_case("resourceGroups")).and_then(|_| segments.next()).map(str::to_owned);
    Ok(Charge {
        period_start: row.usage_date.to_string().trim_matches('"').parse().map_err(ProviderError::sdk(PROVIDER, "read a Cost Management date"))?,
        category: match row.charge_type.as_deref() {
            Some("Purchase") => ChargeCategory::Purchase,
            Some("Tax") => ChargeCategory::Tax,
            Some("Refund" | "RoundingAdjustment") => ChargeCategory::Adjustment,
            _ => ChargeCategory::Usage,
        },
        billed_cost: row.pre_tax_cost.0,
        billing_currency: row.currency,
        quantity: row.usage_quantity.map(|Amount(quantity)| quantity),
        sku_id: named(row.meter_id),
        resource_id,
        resource_group,
        ..
    })
}
