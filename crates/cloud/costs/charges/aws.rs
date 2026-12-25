use core::ops::Range;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use zirbana_accounts::aws::{Account, account_id, read_error};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Charge, ChargeCategory, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const COST: &str = "UnblendedCost";
const QUANTITY: &str = "UsageQuantity";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError> {
        let account = account_id(self.config()).await?;
        let client = Client::new(self.config());
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).clamp(period.start, period.end);
        let (detailed, split) = match charges(&client, &account, &Dimension::ResourceId, recent..period.end).try_collect::<Vec<_>>().await {
            Ok(rows) => (rows.into_iter().map(Ok).collect(), recent),
            Err(error) => (vec![Err(error)], period.end),
        };
        let grouped = charges(&client, &account, &Dimension::Region, period.start..split).collect::<Vec<_>>().await;
        Ok(Statement::new(PROVIDER, Some(account), period, detailed.into_iter().chain(grouped)))
    }
}

fn charges<'query>(client: &'query Client, account: &'query str, detail: &'query Dimension, period: Range<Date>) -> impl Stream<Item = Result<Charge, ProviderError>> + 'query {
    let listed = (!period.is_empty()).then(|| pages(PROVIDER, None, move |token| page(client, account, detail, period.clone(), token)));
    stream::iter(listed).flatten().map_ok(stream::iter).try_flatten()
}

async fn page(
    client: &Client,
    account: &str,
    detail: &Dimension,
    period: Range<Date>,
    token: Option<String>,
) -> Result<(Vec<Result<Charge, ProviderError>>, Result<Option<Option<String>>, ProviderError>), ProviderError> {
    let interval = DateInterval::builder().start(period.start.to_string()).end(period.end.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "form the Cost Explorer date range"))?;
    let filter = Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(account).build()).build();
    let groups = [&Dimension::Service, detail].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
    let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
    let (days, next) = if *detail == Dimension::ResourceId {
        let request = client.get_cost_and_usage_with_resources().time_period(interval).granularity(Granularity::Daily).filter(filter);
        let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer usage by resource"))?;
        (answer.results_by_time, answer.next_page_token)
    } else {
        let request = client.get_cost_and_usage().time_period(interval).granularity(Granularity::Daily).filter(filter);
        let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer daily usage"))?;
        (answer.results_by_time, answer.next_page_token)
    };
    Ok((days.iter().flatten().flat_map(|day| day.groups().iter().map(|group| charge(detail, day, group))).collect(), Ok(next.map(Some))))
}

fn charge(detail: &Dimension, day: &ResultByTime, group: &Group) -> Result<Charge, ProviderError> {
    let unreadable = || ProviderError::sdk(PROVIDER, "read a Cost Explorer charge")(format!("incomplete row for {:?}", group.keys()));
    let metric = |name| {
        let value = group.metrics()?.get(name)?;
        Some((value.amount()?.parse::<Decimal>().ok()?, value.unit().filter(|unit| !matches!(*unit, "" | "N/A"))?.to_owned()))
    };
    let named = |position: usize| group.keys().get(position).filter(|key| !matches!(key.as_str(), "" | "NoResourceId")).cloned();
    let (billed_cost, billing_currency) = metric(COST).ok_or_else(unreadable)?;
    let (quantity, unit) = metric(QUANTITY).unzip();
    let service_name = named(0);
    let category = match service_name.as_deref() {
        Some("Tax") => ChargeCategory::Tax,
        _ if billed_cost.is_sign_negative() => ChargeCategory::Credit,
        _ => ChargeCategory::Usage,
    };
    let (region_id, resource_id) = if *detail == Dimension::ResourceId { (None, named(1)) } else { (named(1), None) };
    Ok(Charge {
        period_start: day.time_period().and_then(|period| period.start().parse().ok()).ok_or_else(unreadable)?,
        category,
        billed_cost,
        billing_currency,
        quantity,
        unit,
        service_name,
        region_id,
        resource_id,
        estimated: day.estimated(),
        ..
    })
}
