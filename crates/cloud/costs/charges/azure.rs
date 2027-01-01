use core::{iter, ops::Range};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream, stream::BoxStream};
use jiff::{Timestamp, civil::Date};
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde::{Deserialize, de::value::MapDeserializer};
use serde_json::{Value, json};
use zirbana_accounts::azure::{PROVIDER, ResourceType, Subscription};
use zirbana_accounts::{ProviderError, http::pages};

use super::{Billing, Charge, ChargeCategory};
use crate::rates::Currency;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct QueryResponse {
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
    currency: Currency,
    charge_type: Option<String>,
    resource_id: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Subscription {
    fn charges(&self, period: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        let is_asked = !period.is_empty();
        let read = async move {
            let first = self.provider_url(ResourceType { namespace: "Microsoft.CostManagement", name: "query", version: "2026-06-01" }, ["query"])?;
            let last = period.end.yesterday().map_err(ProviderError::sdk(PROVIDER, "form the inclusive billing period"))?;
            let query = json!({
                "type": "ActualCost",
                "timeframe": "Custom",
                "timePeriod": { "from": format!("{}T00:00:00Z", period.start), "to": format!("{last}T23:59:59Z") },
                "dataset": {
                    "aggregation": { "total": { "name": "PreTaxCost", "function": "Sum" } },
                    "granularity": "Daily",
                    "grouping": (["ResourceId", "ChargeType"].map(|name| json!({ "type": "Dimension", "name": name }))),
                },
            });
            Ok(pages(PROVIDER, String::from(first), move |link| page(self, link, query.clone()).map_ok(|(rows, next)| (rows, Ok(next)))))
        };
        stream::iter(is_asked.then(|| read.try_flatten_stream())).flatten().map(Result::flatten).boxed()
    }

    async fn billing_account_id(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }
}

async fn page(subscription: &Subscription, link: String, query: Value) -> Result<(Vec<Result<Charge, ProviderError>>, Option<String>), ProviderError> {
    let response = subscription.client.query(&link, &query).await?;
    let page = if response.status == StatusCode::NO_CONTENT { Page::default() } else { response.decode::<QueryResponse>()?.properties };
    Ok((page.rows.iter().map(|row| charge(&page.columns, row)).collect(), page.next_link.filter(|next| !next.is_empty())))
}

fn charge(columns: &[Column], cells: &[Value]) -> Result<Charge, ProviderError> {
    let fields = iter::zip(columns, cells).map(|(column, cell)| (column.name.as_str(), cell));
    let row = serde_path_to_error::deserialize::<_, Row>(MapDeserializer::new(fields)).map_err(ProviderError::sdk(PROVIDER, "read a Cost Management row"))?;
    let resource_id = row.resource_id.filter(|id| !matches!(id.as_str(), "" | "Unassigned" | "Unknown"));
    let mut segments = resource_id.iter().flat_map(|id| id.split('/').skip(3));
    let resource_group = segments.next().filter(|segment| segment.eq_ignore_ascii_case("resourceGroups")).and_then(|_| segments.next()).map(str::to_owned);
    Ok(Charge {
        period_start: row.usage_date.to_string().trim_matches('"').parse().map_err(ProviderError::sdk(PROVIDER, "read a Cost Management date"))?,
        category: match row.charge_type.as_deref() {
            Some("Purchase") => ChargeCategory::Purchase,
            Some("Tax") => ChargeCategory::Tax,
            Some("Credit") => ChargeCategory::Credit,
            Some("Refund" | "RoundingAdjustment") => ChargeCategory::Adjustment,
            _ => ChargeCategory::Usage,
        },
        billed_cost: row.pre_tax_cost,
        billing_currency: row.currency,
        resource_id,
        resource_group,
        description: row.charge_type.filter(|kind| kind != "Usage"),
        ..
    })
}
