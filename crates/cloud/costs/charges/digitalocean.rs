use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use futures::future::{join_all, join3};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages, parse};
use zirbana_accounts::{Provider, ProviderError};

use super::{Balance, Billing, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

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
    current_page: u64,
    total_pages: u64,
    data_points: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
struct Insight {
    start_date: Option<Date>,
    total_amount: Option<Decimal>,
    region: Option<String>,
    sku: Option<String>,
    description: Option<String>,
    group_description: Option<String>,
    usage_team_urn: Option<String>,
}

impl Insight {
    fn charge(self) -> Result<Charge, String> {
        let period_start = self.start_date.ok_or_else(|| "A billing insight omitted the usage date".to_owned())?;
        let billed_cost = self.total_amount.ok_or_else(|| format!("The {period_start} billing insight omitted the amount"))?;
        Ok(Charge {
            region_id: self.region,
            sku_id: self.sku,
            resource_group: self.group_description.filter(|group| !group.is_empty()),
            sub_account_id: self.usage_team_urn,
            description: self.description,
            estimated: true,
            ..Charge::new(period_start, billed_cost, "USD".to_owned())
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let window = |start: Date| start..start.saturating_add(31.days()).min(period.end);
        let windows = iter::successors((!period.is_empty()).then(|| window(period.start)), |dates| (dates.end < period.end).then(|| window(dates.end)));
        let usage = join_all(windows.map(|dates| insights(self, dates)));
        let (account, balance, usage) = join3(self.account(), self.get::<Balances>(["customers", "my", "balance"], &[]), usage).await;
        let team = account.map(|account| account.team().map(str::to_owned));
        let unknown = match &team {
            Ok(Some(_)) => None,
            Ok(None) => Some("DigitalOcean did not report the billing team".to_owned()),
            Err(error) => Some(error.to_string()),
        };
        let warnings = unknown.into_iter().chain(balance.as_ref().err().map(ToString::to_string)).map(Err);
        let balances = balance.map_or_default(|held| {
            let amounts = [("account", held.account_balance), ("month to date", held.month_to_date_balance), ("usage", held.month_to_date_usage)];
            amounts.into_iter().filter_map(|(name, amount)| Some(Balance { name, amount: amount?, reported: held.generated_at })).collect()
        });
        Ok(Statement { balances, ..Statement::new(PROVIDER, team.ok().flatten(), period, usage.into_iter().flatten().chain(warnings)) })
    }
}

async fn insights(client: &Client, window: Range<Date>) -> Vec<Result<Charge, String>> {
    let start = window.start.to_string();
    let last = window.end.yesterday().unwrap_or(window.start).to_string();
    let (read, failure) = gather(pages(PROVIDER, 1_u64, |page| read_page(client, &start, &last, page))).await;
    let within = |row: &Result<Charge, String>| row.as_ref().map_or(true, |charge| window.contains(&charge.period_start));
    read.into_iter().flatten().filter(within).chain(failure.map(|error| Err(error.to_string()))).collect()
}

async fn read_page(client: &Client, start: &str, last: &str, page: u64) -> Result<(Vec<Result<Charge, String>>, Result<Option<u64>, ProviderError>), ProviderError> {
    let found = client.get::<Insights>(["billing", "my", "insights", start, last], &[("page", &page.to_string()), ("per_page", "200")]).await?;
    let empty = page == 1 && found.total_pages == 0 && found.data_points.is_empty();
    (found.current_page == page && (page <= found.total_pages || empty)).then_some(()).ok_or_else(|| {
        ProviderError::sdk(PROVIDER, "read billing insights")(format!("requested page {page} for {start} through {last}, received page {} of {}", found.current_page, found.total_pages))
    })?;
    let rows = found
        .data_points
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            parse::<Insight>(item.get().as_bytes()).map_err(|error| format!("DigitalOcean billing insight {} of page {page} for {start} through {last}: {error}", index + 1)).and_then(Insight::charge)
        })
        .collect();
    Ok((rows, Ok(page.checked_add(1).filter(|next| *next <= found.total_pages))))
}
