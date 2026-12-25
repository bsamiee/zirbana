use core::ops::Range;

use async_trait::async_trait;
use futures::future::join3;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Balance, Billing, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CURRENCY: &str = "USD";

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
        let team = async { self.account().await?.team().map(str::to_owned).ok_or_else(|| PROVIDER.refuse("the account", "it reports no billing team")) };
        let balance = self.get::<Balances>(["customers", "my", "balance"], &[]);
        let ((team, unidentified), (held, unread), charges) = join3(gather(stream::once(team)), gather(stream::once(balance)), charges(self, period.clone()).collect::<Vec<_>>()).await;
        let balances = held.into_iter().flat_map(|held| {
            let amounts = [("account", held.account_balance), ("month to date", held.month_to_date_balance), ("usage", held.month_to_date_usage)];
            amounts.map(|(name, amount)| Balance { name, amount, billing_currency: CURRENCY, reported: held.generated_at })
        });
        let charges = charges.into_iter().chain(unidentified.into_iter().chain(unread).map(Err));
        Ok(Statement { balances: balances.collect(), ..Statement::new(PROVIDER, team.into_iter().next(), period, charges) })
    }
}

fn charges(client: &Client, period: Range<Date>) -> impl Stream<Item = Result<Charge, ProviderError>> + '_ {
    let last = period.end.saturating_sub(1.day());
    let months = period.start.series(31.days()).take_while(move |start| *start <= last);
    let listed = stream::select_all(months.map(|start| pages(PROVIDER, 1, move |page| insights(client, start, start.saturating_add(30.days()).min(last), page)).boxed()));
    listed.map_ok(|rows| stream::iter(rows).map(charge)).try_flatten()
}

async fn insights(client: &Client, start: Date, last: Date, page: u64) -> Result<(Vec<Value>, Result<Option<u64>, ProviderError>), ProviderError> {
    let path = ["billing", "my", "insights", &start.to_string(), &last.to_string()];
    let found = client.get::<Insights>(path, &[("page", &page.to_string()), ("per_page", "200")]).await?;
    Ok((found.data_points, Ok((page < found.total_pages).then_some(page + 1))))
}

fn charge(row: Value) -> Result<Charge, ProviderError> {
    let insight = serde_path_to_error::deserialize::<_, Insight>(row).map_err(ProviderError::sdk(PROVIDER, "read a billing insight"))?;
    let stated = |text: Option<String>| text.filter(|text| !text.is_empty());
    Ok(Charge {
        period_start: insight.start_date,
        billed_cost: insight.total_amount,
        billing_currency: CURRENCY.to_owned(),
        region_id: stated(insight.region),
        sku_id: stated(insight.sku),
        resource_group: stated(insight.group_description),
        sub_account_id: stated(insight.usage_team_urn),
        description: stated(insight.description),
        estimated: true,
        ..
    })
}
