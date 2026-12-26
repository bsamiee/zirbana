use core::ops::Range;

use async_trait::async_trait;
use futures::{Stream, StreamExt, future::join3, stream};
use jiff::{
    Timestamp, ToSpan,
    civil::{Date, date},
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::{Provider, ProviderError, digitalocean::Client, http::pages};

use super::{Balance, Billing, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const CURRENCY: &str = "USD";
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
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let team = async { self.team().await?.ok_or_else(|| Provider::Digitalocean.refuse("the account", "it reports no billing team")) };
        let read_balance = self.get::<Balances>(["customers", "my", "balance"], &[]);
        let (team, reported_balance, charges) = join3(team, read_balance, charges(self, period.clone()).collect::<Vec<_>>()).await;
        let balances = reported_balance
            .iter()
            .flat_map(|balance| {
                let amounts = [("account", balance.account_balance), ("month to date", balance.month_to_date_balance), ("usage", balance.month_to_date_usage)];
                amounts.map(|(name, amount)| Balance { name, amount, billing_currency: CURRENCY, reported: balance.generated_at })
            })
            .collect();
        let (account, team_failure) = team.map_or_else(|error| (None, Some(error)), |id| (Some(id), None));
        let missing =
            (period.start < FIRST_INSIGHT && !period.is_empty()).then(|| Provider::Digitalocean.refuse(format_args!("charges before {FIRST_INSIGHT}"), "Billing Insights has no data for those dates"));
        let charges = charges.into_iter().chain([missing, team_failure, reported_balance.err()].into_iter().flatten().map(Err));
        Ok(Statement { balances, ..Statement::new(Provider::Digitalocean, account, period, charges) })
    }
}

fn charges(client: &Client, period: Range<Date>) -> impl Stream<Item = Result<Charge, ProviderError>> + '_ {
    let last = period.end.saturating_sub(1.day());
    let starts = period.start.max(FIRST_INSIGHT).series(31.days()).take_while(move |start| *start < period.end);
    stream::iter(starts)
        .flat_map(move |start| {
            let end = start.saturating_add(30.days()).min(last);
            pages(Provider::Digitalocean, 1, move |page| insights(client, start, end, page))
        })
        .map(|row| row.and_then(charge))
}

async fn insights(client: &Client, start: Date, last: Date, page: u64) -> Result<(Vec<Value>, Result<Option<u64>, ProviderError>), ProviderError> {
    let path = ["billing", "my", "insights", &start.to_string(), &last.to_string()];
    let insights = client.get::<Insights>(path, &[("page", &page.to_string()), ("per_page", "200")]).await?;
    Ok((insights.data_points, Ok((page < insights.total_pages).then(|| page + 1))))
}

fn charge(row: Value) -> Result<Charge, ProviderError> {
    let insight = serde_path_to_error::deserialize::<_, Insight>(row).map_err(ProviderError::sdk(Provider::Digitalocean, "read a billing insight"))?;
    let nonempty = |text: Option<String>| text.filter(|text| !text.is_empty());
    Ok(Charge {
        period_start: insight.start_date,
        billed_cost: insight.total_amount,
        billing_currency: CURRENCY.to_owned(),
        region_id: nonempty(insight.region),
        sku_id: nonempty(insight.sku),
        resource_group: nonempty(insight.group_description),
        sub_account_id: nonempty(insight.usage_team_urn),
        description: nonempty(insight.description),
        estimated: true,
        ..
    })
}
