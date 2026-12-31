use core::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use jiff::{
    Timestamp, ToSpan,
    civil::{Date, date},
};
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::{PROVIDER, Team};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Balance, Billing, Charge};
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
impl Billing for Team {
    async fn billing_account_id(&self) -> Result<Option<String>, ProviderError> { self.account().await?.ok_or_else(|| PROVIDER.refuse("the account", "it reports no billing team")).map(Some) }

    async fn balances(&self) -> Result<Vec<Balance>, ProviderError> {
        let Balances { account_balance, generated_at: reported, month_to_date_balance, month_to_date_usage } = self.client.get(["customers", "my", "balance"], &[]).await?;
        let amounts = [("account", account_balance), ("month to date", month_to_date_balance), ("usage", month_to_date_usage)];
        Ok(amounts.map(|(name, amount)| Balance { name: name.to_owned(), amount, billing_currency: Currency::USD, reported }).into())
    }

    fn charges(&self, Range { start, end }: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        const UNKNOWN: Refusal = Refusal::Unsupported("Billing Insights has no data for them");
        let missing = (start < FIRST_INSIGHT).then(|| Err(PROVIDER.refuse(format_args!("the charges before {FIRST_INSIGHT}"), UNKNOWN)));
        let starts = start.max(FIRST_INSIGHT).series(31.days()).take_while(move |start| *start < end);
        let insights = stream::iter(starts).flat_map(move |start| {
            let [first, last] = [start, start.saturating_add(30.days()).min(end.saturating_sub(1.day()))].map(|date| date.to_string());
            self.client.rows::<Insight>(["billing", "my", "insights", &first, &last], [])
        });
        stream::iter(missing).chain(insights.map_ok(Charge::from)).boxed()
    }
}

impl From<Insight> for Charge {
    fn from(insight: Insight) -> Self {
        let nonempty = |text: Option<String>| text.filter(|text| !text.is_empty());
        Self {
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
        }
    }
}
