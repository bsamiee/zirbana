use core::ops::Range;

use async_trait::async_trait;
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, stream, stream::BoxStream};
use jiff::{
    Timestamp, ToSpan,
    civil::{Date, date},
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::{Provider, ProviderError, digitalocean::Client, http::pages};

use super::{Balance, Billing, Charge, Entry};
use crate::rates::Currency;

// --- [VALUES] --------------------------------------------------------------------------

const FIRST_INSIGHT: Date = date(2025, 12, 1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Balances {
    account_balance: Decimal,
    generated_at: Timestamp,
    month_to_date_balance: Decimal,
    month_to_date_usage: Decimal,
}

#[derive(Deserialize)]
struct Insights {
    total_pages: u64,
    data_points: Vec<Value>,
}

#[derive(Deserialize)]
struct Insight {
    start_date: Date,
    total_amount: Decimal,
    region: Option<String>,
    sku: Option<String>,
    description: Option<String>,
    group_description: Option<String>,
    usage_team_urn: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    fn supplier(&self) -> Provider { Provider::Digitalocean }

    fn entries(&self, period: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>> {
        let team = async move { self.team().await?.map(Entry::Account).ok_or_else(|| Provider::Digitalocean.refuse("the account", "it reports no billing team")) };
        let missing = (period.start < FIRST_INSIGHT).then(|| Entry::Omission(format!("charges before {FIRST_INSIGHT}, for which Billing Insights has no data")));
        let charges = insights(self, period).map(|row| row.and_then(|row| charge(row).map(Entry::Charge)));
        vec![team.into_stream().boxed(), balances(self).boxed(), stream::iter(missing.map(Ok)).chain(charges).boxed()]
    }
}

fn balances(client: &Client) -> impl Stream<Item = Result<Entry, ProviderError>> + Send + '_ {
    let read = async move {
        let Balances { account_balance, generated_at: reported, month_to_date_balance, month_to_date_usage } = client.get(["customers", "my", "balance"], &[]).await?;
        let amounts = [("account", account_balance), ("month to date", month_to_date_balance), ("usage", month_to_date_usage)];
        Ok::<_, ProviderError>(stream::iter(amounts.map(|(name, amount)| Ok(Entry::Balance(Balance { name, amount, billing_currency: Currency::USD, reported })))))
    };
    read.try_flatten_stream()
}

fn insights(client: &Client, period: Range<Date>) -> impl Stream<Item = Result<Value, ProviderError>> + Send + '_ {
    let last = period.end.saturating_sub(1.day());
    let starts = period.start.max(FIRST_INSIGHT).series(31.days()).take_while(move |start| *start < period.end);
    stream::iter(starts).flat_map(move |start| {
        let dates = [start, start.saturating_add(30.days()).min(last)].map(|date| date.to_string());
        pages(Provider::Digitalocean, 1_u64, move |page| {
            let [first, last] = dates.clone();
            async move {
                let path = ["billing", "my", "insights", &first, &last];
                let Insights { total_pages, data_points } = client.get(path, &[("page", &page.to_string()), ("per_page", "200")]).await?;
                Ok((data_points, Ok((page < total_pages).then(|| page + 1))))
            }
        })
    })
}

fn charge(row: Value) -> Result<Charge, ProviderError> {
    let insight = serde_path_to_error::deserialize::<_, Insight>(row).map_err(ProviderError::sdk(Provider::Digitalocean, "read a billing insight"))?;
    let nonempty = |text: Option<String>| text.filter(|text| !text.is_empty());
    Ok(Charge {
        period_start: insight.start_date,
        billed_cost: insight.total_amount,
        billing_currency: Currency::USD,
        region_id: nonempty(insight.region),
        sku_id: nonempty(insight.sku),
        resource_group: nonempty(insight.group_description),
        sub_account_id: nonempty(insight.usage_team_urn),
        description: nonempty(insight.description),
        estimated: true,
        ..
    })
}
