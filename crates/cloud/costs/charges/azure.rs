use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use jiff::civil::Date;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde::de::value::MapDeserializer;
use serde_json::{Value, json};
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::http::pages;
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
    rows: Vec<Vec<Value>>,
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
    pre_tax_cost: Decimal,
    currency: String,
    usage_quantity: Option<Decimal>,
    charge_type: Option<String>,
    resource_id: Option<String>,
    resource_location: Option<String>,
    service_name: Option<String>,
    part_number: Option<String>,
    meter: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Subscription {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let first = self.resource_url(["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?;
        let last = period.end.yesterday().map_err(ProviderError::sdk(PROVIDER, "form the inclusive billing period"))?;
        let payload = json!({
            "type": "ActualCost",
            "timeframe": "Custom",
            "timePeriod": { "from": format!("{}T00:00:00Z", period.start), "to": format!("{last}T23:59:59Z") },
            "dataset": {
                "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" }, "quantity": { "name": "UsageQuantity", "function": "Sum" } },
                "granularity": "Daily",
                "grouping": (["ResourceId", "ResourceLocation", "ServiceName", "PartNumber", "Meter", "ChargeType"].map(|name| json!({ "type": "Dimension", "name": name }))),
            },
        });
        let read = async |link: String| {
            let answer = self.client.query(&link, &payload).await?;
            let page = if answer.status == StatusCode::NO_CONTENT { Page::default() } else { answer.decode::<Answer>()?.properties };
            let charges = page.rows.iter().map(|row| charge(&page.columns, row)).collect::<Vec<_>>();
            Ok((charges, Ok(page.next_link.filter(|next| !next.is_empty()))))
        };
        let charges = pages(PROVIDER, String::from(first), read).map_ok(stream::iter).try_flatten().collect::<Vec<_>>().await;
        Ok(Statement::new(PROVIDER, Some(self.id.clone()), period, charges))
    }
}

fn charge(columns: &[Column], cells: &[Value]) -> Result<Charge, ProviderError> {
    let fields = iter::zip(columns, cells).map(|(column, cell)| (column.name.as_str(), cell));
    let row = serde_path_to_error::deserialize::<_, Row>(MapDeserializer::new(fields)).map_err(ProviderError::sdk(PROVIDER, "read a Cost Management row"))?;
    let stated = |text: Option<String>| text.filter(|text| !matches!(text.as_str(), "" | "Unassigned" | "Unknown"));
    let resource_id = stated(row.resource_id);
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
        billed_cost: row.pre_tax_cost,
        billing_currency: row.currency,
        quantity: row.usage_quantity,
        service_name: stated(row.service_name),
        region_id: stated(row.resource_location),
        sku_id: stated(row.part_number),
        resource_id,
        resource_group,
        description: stated(row.meter),
        ..
    })
}
