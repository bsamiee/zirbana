use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages, parse};
use zirbana_accounts::{Provider, ProviderError};

use super::{Balance, BillingProvider, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

#[async_trait]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { PROVIDER }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let client = &self.client;
        let (account, balance, (charges, warnings)) = futures::future::join3(client.account(), balances(client), usage(client, &period)).await;
        let team = account.map(|account| account.team().map(str::to_owned));
        let unknown = match &team {
            Ok(Some(_)) => None,
            Ok(None) => Some("DigitalOcean did not report the billing team".to_owned()),
            Err(error) => Some(error.to_string()),
        };
        let warnings = warnings.into_iter().chain(unknown).chain(balance.as_ref().err().map(ToString::to_string)).collect();
        let balances = balance.map_or_default(|held| {
            let amounts = [("account", held.account_balance), ("month to date", held.month_to_date_balance), ("usage", held.month_to_date_usage)];
            amounts.into_iter().filter_map(|(name, amount)| Some(Balance { name, amount: amount?, reported: held.generated_at })).collect()
        });
        Ok(Statement { balances, ..Statement::new(PROVIDER, team.ok().flatten(), period, (charges, warnings)) })
    }
}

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
        Ok(Charge {
            period_start,
            billed_cost: self.total_amount.ok_or_else(|| format!("The {period_start} billing insight omitted the amount"))?,
            billing_currency: "USD".to_owned(),
            service_name: None,
            region_id: self.region,
            sku_id: self.sku,
            resource_id: None,
            resource_group: self.group_description.filter(|group| !group.is_empty()),
            sub_account_id: self.usage_team_urn,
            description: self.description,
            estimated: true,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn balances(client: &Client) -> Result<Balances, ProviderError> { client.get(["customers", "my", "balance"], &[]).await }

async fn usage(client: &Client, period: &Range<Date>) -> (Vec<Charge>, Vec<String>) {
    let window = |start: Date| start..start.saturating_add(31.days()).min(period.end);
    let windows = iter::successors((!period.is_empty()).then(|| window(period.start)), |dates| (dates.end < period.end).then(|| window(dates.end)));
    let (mut charges, mut warnings) = (Vec::new(), Vec::new());
    for dates in windows {
        let (rows, failures) = insights(client, dates).await;
        charges.extend(rows);
        warnings.extend(failures);
    }
    (charges, warnings)
}

async fn insights(client: &Client, window: Range<Date>) -> (Vec<Charge>, Vec<String>) {
    let start = window.start.to_string();
    let last = window.end.yesterday().unwrap_or(window.start).to_string();
    let listing = pages(PROVIDER, 1_u64, |page| read_page(client, &start, &last, page));
    let (charges, warnings) = gather(listing).await;
    (charges.into_iter().filter(move |charge| window.contains(&charge.period_start)).collect(), warnings)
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
