use core::{iter, ops::Range};

use async_trait::async_trait;
use futures::{Stream, StreamExt, TryFutureExt, stream, stream::BoxStream};
use jiff::{Timestamp, civil::Date};
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde::{Deserialize, de::value::MapDeserializer};
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, azure::Subscription, http::pages};

use super::{Billing, Charge, ChargeCategory, Entry};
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
    fn supplier(&self) -> Provider { Provider::Azure }

    fn entries(&self, period: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>> {
        vec![stream::iter([Ok(Entry::Account(self.id.clone()))]).boxed(), charges(self, period).boxed()]
    }
}

fn charges(subscription: &Subscription, period: Range<Date>) -> impl Stream<Item = Result<Entry, ProviderError>> + Send + '_ {
    let read = async move {
        let first = subscription.resource_url(["providers", "Microsoft.CostManagement", "query"], "2026-06-01")?;
        let last = period.end.yesterday().map_err(ProviderError::sdk(Provider::Azure, "form the inclusive billing period"))?;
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
        Ok(pages(Provider::Azure, String::from(first), move |link| page(subscription, link, query.clone()).map_ok(|(rows, next)| (rows, Ok(next)))))
    };
    read.try_flatten_stream().map(|row| row.flatten().map(Entry::Charge))
}

async fn page(subscription: &Subscription, link: String, query: Value) -> Result<(Vec<Result<Charge, ProviderError>>, Option<String>), ProviderError> {
    let response = subscription.client.query(&link, &query).await?;
    let page = if response.status == StatusCode::NO_CONTENT { Page::default() } else { response.decode::<QueryResponse>()?.properties };
    Ok((page.rows.iter().map(|row| charge(&page.columns, row)).collect(), page.next_link.filter(|next| !next.is_empty())))
}

fn charge(columns: &[Column], cells: &[Value]) -> Result<Charge, ProviderError> {
    let fields = iter::zip(columns, cells).map(|(column, cell)| (column.name.as_str(), cell));
    let row = serde_path_to_error::deserialize::<_, Row>(MapDeserializer::new(fields)).map_err(ProviderError::sdk(Provider::Azure, "read a Cost Management row"))?;
    let resource_id = row.resource_id.filter(|id| !matches!(id.as_str(), "" | "Unassigned" | "Unknown"));
    let mut segments = resource_id.iter().flat_map(|id| id.split('/').skip(3));
    let resource_group = segments.next().filter(|segment| segment.eq_ignore_ascii_case("resourceGroups")).and_then(|_| segments.next()).map(str::to_owned);
    Ok(Charge {
        period_start: row.usage_date.to_string().trim_matches('"').parse().map_err(ProviderError::sdk(Provider::Azure, "read a Cost Management date"))?,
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
