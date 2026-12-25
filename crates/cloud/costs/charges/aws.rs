use core::iter;
use core::ops::Range;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::future::join3;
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

const BESIDES_USAGE: [(&str, ChargeCategory); 7] = [
    ("Credit", ChargeCategory::Credit),
    ("Fee", ChargeCategory::Purchase),
    ("Refund", ChargeCategory::Adjustment),
    ("RIFee", ChargeCategory::Purchase),
    ("SavingsPlanRecurringFee", ChargeCategory::Purchase),
    ("SavingsPlanUpfrontFee", ChargeCategory::Purchase),
    ("Tax", ChargeCategory::Tax),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError> {
        let account = account_id(self.config()).await?;
        let client = Client::new(self.config());
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).clamp(period.start, period.end);
        let (by_resource, earlier, besides_usage) = Box::pin(join3(
            charges(&client, &account, &Dimension::ResourceId, recent..period.end).try_collect::<Vec<_>>(),
            charges(&client, &account, &Dimension::Region, period.start..recent).collect::<Vec<_>>(),
            charges(&client, &account, &Dimension::RecordType, period.clone()).collect::<Vec<_>>(),
        ))
        .await;
        let latest = match by_resource {
            Ok(rows) => rows.into_iter().map(Ok).collect::<Vec<_>>(),
            Err(error) => {
                let by_region = charges(&client, &account, &Dimension::Region, recent..period.end).collect::<Vec<_>>().await;
                iter::once(Err(error)).chain(by_region).collect()
            }
        };
        Ok(Statement::new(PROVIDER, Some(account), period, latest.into_iter().chain(earlier).chain(besides_usage)))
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
    let among = |key: Dimension, values: Vec<String>| Expression::builder().dimensions(DimensionValues::builder().key(key).set_values(Some(values)).build()).build();
    let besides_usage = among(Dimension::RecordType, BESIDES_USAGE.map(|(kind, _)| kind.to_owned()).to_vec());
    let kinds = match detail {
        Dimension::RecordType => besides_usage,
        _ => Expression::builder().not(besides_usage).build(),
    };
    let filter = Expression::builder().and(among(Dimension::LinkedAccount, vec![account.to_owned()])).and(kinds).build();
    let groups = [&Dimension::Service, detail].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
    let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
    let (days, next) = if *detail == Dimension::ResourceId {
        let request = client.get_cost_and_usage_with_resources().time_period(interval).granularity(Granularity::Daily).filter(filter);
        let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer usage by resource"))?;
        (answer.results_by_time, answer.next_page_token)
    } else {
        let operation = match detail {
            Dimension::RecordType => "read Cost Explorer fees, taxes, credits and refunds",
            _ => "read Cost Explorer usage by region",
        };
        let request = client.get_cost_and_usage().time_period(interval).granularity(Granularity::Daily).filter(filter);
        let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await.map_err(read_error(operation))?;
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
    let named = |position: usize| group.keys().get(position).filter(|key| !matches!(key.as_str(), "" | "NoRegion" | "NoResourceId")).cloned();
    let (billed_cost, billing_currency) = metric(COST).ok_or_else(unreadable)?;
    let (quantity, unit) = metric(QUANTITY).unzip();
    let charge = Charge {
        period_start: day.time_period().and_then(|period| period.start().parse().ok()).ok_or_else(unreadable)?,
        billed_cost,
        billing_currency,
        quantity,
        unit,
        service_name: named(0),
        estimated: day.estimated(),
        ..
    };
    Ok(match detail {
        Dimension::ResourceId => Charge { resource_id: named(1), ..charge },
        Dimension::RecordType => {
            let description = named(1);
            let category = BESIDES_USAGE.iter().find(|(kind, _)| description.as_deref() == Some(*kind)).map_or(ChargeCategory::Usage, |(_, category)| *category);
            Charge { category, description, ..charge }
        }
        _ => Charge { region_id: named(1), ..charge },
    })
}
