use core::ops::Range;

use async_trait::async_trait;
use futures::{FutureExt, Stream, StreamExt, TryStreamExt, stream, stream::BoxStream};
use jiff::{
    Timestamp, ToSpan,
    civil::{Date, date},
};
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Provider, ProviderError, digitalocean::Client};

use super::{Balance, Billing, Charge, Statement};
use crate::{Gap, rates::Currency};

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
impl Billing for Client {
    fn parts(&self, period: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Statement, ProviderError>>> {
        let team = async move {
            let team = self.team().await?.ok_or_else(|| Provider::Digitalocean.refuse("the account", "it reports no billing team"))?;
            Ok::<_, ProviderError>(Statement { billing_account_ids: [team].into(), .. })
        };
        let missing = (period.start < FIRST_INSIGHT).then(|| Gap::Omitted(format!("charges before {FIRST_INSIGHT}, for which Billing Insights has no data")));
        let missing = missing.map(|gap| Ok(Statement { gaps: [gap].into(), .. }));
        let charges = insights(self, period).map_ok(|insight| Charge::from(insight).into());
        vec![team.into_stream().boxed(), balances(self).into_stream().boxed(), stream::iter(missing).chain(charges).boxed()]
    }
}

async fn balances(client: &Client) -> Result<Statement, ProviderError> {
    let Balances { account_balance, generated_at: reported, month_to_date_balance, month_to_date_usage } = client.get(["customers", "my", "balance"], &[]).await?;
    let amounts = [("account", account_balance), ("month to date", month_to_date_balance), ("usage", month_to_date_usage)];
    Ok(Statement { balances: amounts.map(|(name, amount)| Balance { name: name.to_owned(), amount, billing_currency: Currency::USD, reported }).into(), .. })
}

fn insights(client: &Client, period: Range<Date>) -> impl Stream<Item = Result<Insight, ProviderError>> + Send + '_ {
    let last = period.end.saturating_sub(1.day());
    let starts = period.start.max(FIRST_INSIGHT).series(31.days()).take_while(move |start| *start < period.end);
    stream::iter(starts).flat_map(move |start| {
        let [first, last] = [start, start.saturating_add(30.days()).min(last)].map(|date| date.to_string());
        client.rows(["billing", "my", "insights", &first, &last], [])
    })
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
