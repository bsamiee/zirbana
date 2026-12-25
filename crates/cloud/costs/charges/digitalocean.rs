use core::ops::Range;

use async_trait::async_trait;
use futures::future::join3;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Provider, ProviderError};

use super::{Balance, Billing, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CURRENCY: &str = "USD";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Balances {
    account_balance: Option<Decimal>,
    generated_at: Option<Timestamp>,
    month_to_date_balance: Option<Decimal>,
    month_to_date_usage: Option<Decimal>,
}

#[derive(Deserialize)]
struct Insights {
    total_pages: u64,
    data_points: Vec<Box<RawValue>>,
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

impl From<Insight> for Charge {
    fn from(insight: Insight) -> Self {
        let [region_id, sku_id, description, resource_group, sub_account_id] =
            [insight.region, insight.sku, insight.description, insight.group_description, insight.usage_team_urn].map(|text| text.filter(|text| !text.is_empty()));
        Self {
            period_start: insight.start_date,
            billed_cost: insight.total_amount,
            billing_currency: CURRENCY.to_owned(),
            region_id,
            sku_id,
            resource_group,
            sub_account_id,
            description,
            estimated: true,
            ..
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let (account, balance, charges) = join3(self.account(), self.get::<Balances>(["customers", "my", "balance"], &[]), charges(self, period.clone()).collect::<Vec<_>>()).await;
        let unnamed = || PROVIDER.refuse("the account", "it reports no billing team");
        let team = account.and_then(|account| account.team().map(str::to_owned).ok_or_else(unnamed));
        let (team, unidentified) = team.map_or_else(|error| (None, Some(error)), |team| (Some(team), None));
        let (balances, unread) = balance.map_or_else(
            |error| (Vec::new(), Some(error)),
            |held| {
                let amounts = [("account", held.account_balance), ("month to date", held.month_to_date_balance), ("usage", held.month_to_date_usage)];
                (amounts.into_iter().filter_map(|(name, amount)| Some(Balance { name, amount: amount?, billing_currency: CURRENCY.to_owned(), reported: held.generated_at })).collect(), None)
            },
        );
        Ok(Statement { balances, ..Statement::new(PROVIDER, team, period, charges.into_iter().chain(unidentified.into_iter().chain(unread).map(Err))) })
    }
}

fn charges(client: &Client, period: Range<Date>) -> impl Stream<Item = Result<Charge, ProviderError>> + '_ {
    let last = period.end.saturating_sub(1.day());
    let months = period.start.series(31.days()).take_while(move |start| *start <= last);
    let listed = stream::select_all(months.map(|start| pages(PROVIDER, 1, move |page| insights(client, start, start.saturating_add(30.days()).min(last), page)).boxed()));
    let decoded = |row: Box<RawValue>| parse::<Insight>(row.get().as_bytes()).map(Charge::from).map_err(ProviderError::sdk(PROVIDER, "read a billing insight"));
    listed.map_ok(move |rows| stream::iter(rows).map(decoded)).try_flatten()
}

async fn insights(client: &Client, start: Date, last: Date, page: u64) -> Result<(Vec<Box<RawValue>>, Result<Option<u64>, ProviderError>), ProviderError> {
    let path = ["billing", "my", "insights", &start.to_string(), &last.to_string()];
    let found = client.get::<Insights>(path, &[("page", &page.to_string()), ("per_page", "200")]).await?;
    Ok((found.data_points, Ok((page < found.total_pages).then_some(page + 1))))
}
