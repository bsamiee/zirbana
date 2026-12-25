use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::future::join3;
use futures::{StreamExt, TryStreamExt, stream};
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

const BESIDES_USAGE: [(ChargeCategory, &[&str]); 4] = [
    (ChargeCategory::Adjustment, &["Refund"]),
    (ChargeCategory::Credit, &["Credit"]),
    (ChargeCategory::Purchase, &["Fee", "RIFee", "SavingsPlanRecurringFee", "SavingsPlanUpfrontFee"]),
    (ChargeCategory::Tax, &["Tax"]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError> {
        let account = account_id(self.config()).await?;
        let client = Client::new(self.config());
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).clamp(period.start, period.end);
        let (by_resource, earlier, besides_usage) = Box::pin(join3(
            charges(&client, &account, &Dimension::ResourceId, recent..period.end),
            charges(&client, &account, &Dimension::Region, period.start..recent),
            charges(&client, &account, &Dimension::RecordType, period.clone()),
        ))
        .await;
        let by_resource = by_resource.into_iter().collect::<Result<Vec<_>, _>>();
        let unread = if by_resource.is_ok() { period.end } else { recent };
        let latest = charges(&client, &account, &Dimension::Region, unread..period.end).await;
        let by_resource = by_resource.map_or_else(|error| vec![Err(error)], |rows| rows.into_iter().map(Ok).collect());
        Ok(Statement::new(PROVIDER, Some(account), period, by_resource.into_iter().chain(latest).chain(earlier).chain(besides_usage)))
    }
}

async fn charges(client: &Client, account: &str, detail: &Dimension, Range { start, end }: Range<Date>) -> Vec<Result<Charge, ProviderError>> {
    let listed = pages(PROVIDER, None, async |token: Option<String>| {
        let interval = DateInterval::builder().start(start.to_string()).end(end.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "form the Cost Explorer date range"))?;
        let among = |key: Dimension, values: Vec<String>| Expression::builder().dimensions(DimensionValues::builder().key(key).set_values(Some(values)).build()).build();
        let besides_usage = among(Dimension::RecordType, BESIDES_USAGE.iter().flat_map(|(_, kinds)| *kinds).map(|kind| (*kind).to_owned()).collect());
        let kinds = if *detail == Dimension::RecordType { besides_usage } else { Expression::builder().not(besides_usage).build() };
        let filter = Expression::builder().and(among(Dimension::LinkedAccount, vec![account.to_owned()])).and(kinds).build();
        let groups = [&Dimension::Service, detail].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
        let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
        macro_rules! read {
            ($call:expr, $operation:literal) => {{
                let request = $call.time_period(interval).granularity(Granularity::Daily).filter(filter).set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token);
                let answer = request.send().await.map_err(read_error($operation))?;
                (answer.results_by_time, answer.next_page_token)
            }};
        }
        let (days, next) = match detail {
            Dimension::ResourceId => read!(client.get_cost_and_usage_with_resources(), "read Cost Explorer usage by resource"),
            Dimension::RecordType => read!(client.get_cost_and_usage(), "read Cost Explorer fees, taxes, credits and refunds"),
            _ => read!(client.get_cost_and_usage(), "read Cost Explorer usage by region"),
        };
        Ok((days.iter().flatten().flat_map(|day| day.groups().iter().map(|group| charge(detail, day, group))).collect::<Vec<_>>(), Ok(next.map(Some))))
    });
    stream::iter((start < end).then_some(listed)).flatten().map_ok(stream::iter).try_flatten().collect().await
}

fn charge(detail: &Dimension, day: &ResultByTime, group: &Group) -> Result<Charge, ProviderError> {
    let unreadable = || ProviderError::sdk(PROVIDER, "read a Cost Explorer charge")(format!("incomplete row for {:?}", group.keys()));
    let metric = |name| {
        let value = group.metrics()?.get(name)?;
        Some((value.amount()?.parse::<Decimal>().ok()?, value.unit().filter(|unit| !matches!(*unit, "" | "N/A"))?.to_owned()))
    };
    let named = |wanted: Dimension| {
        let (_, key) = iter::zip([&Dimension::Service, detail], group.keys()).find(|(dimension, _)| **dimension == wanted)?;
        (!matches!(key.as_str(), "" | "NoRegion" | "NoResourceId")).then(|| key.clone())
    };
    let (billed_cost, billing_currency) = metric(COST).ok_or_else(unreadable)?;
    let (quantity, unit) = metric(QUANTITY).unzip();
    let description = named(Dimension::RecordType);
    let category = BESIDES_USAGE.iter().find(|(_, kinds)| description.as_deref().is_some_and(|kind| kinds.contains(&kind))).map_or(ChargeCategory::Usage, |(category, _)| *category);
    Ok(Charge {
        period_start: day.time_period().and_then(|period| period.start().parse().ok()).ok_or_else(unreadable)?,
        category,
        billed_cost,
        billing_currency,
        quantity,
        unit,
        service_name: named(Dimension::Service),
        region_id: named(Dimension::Region),
        resource_id: named(Dimension::ResourceId),
        description,
        estimated: day.estimated(),
        ..
    })
}
