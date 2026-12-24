use core::ops::Range;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::operation::get_cost_and_usage_with_resources::GetCostAndUsageWithResourcesError;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, MetricValue, ResultByTime};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use zirbana_accounts::aws::{Account, account_id, read_error};
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const COST: &str = "UnblendedCost";
const QUANTITY: &str = "UsageQuantity";

// --- [TYPES] ---------------------------------------------------------------------------

struct Query<'account> {
    client: Client,
    account: &'account str,
    detail: Dimension,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError> {
        let account = account_id(self.config()).await?;
        let query = |detail| Query { client: Client::new(self.config()), account: &account, detail };
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).clamp(period.start, period.end);
        let (mut detailed, refused) = query(Dimension::ResourceId).charges(recent..period.end).await;
        let split = if refused.is_some() {
            detailed.clear();
            period.end
        } else {
            recent
        };
        let (grouped, failure) = query(Dimension::Region).charges(period.start..split).await;
        let warnings = [refused, failure].into_iter().flatten().map(|error| Err(error.to_string()));
        Ok(Statement::new(PROVIDER, Some(account.clone()), period, detailed.into_iter().chain(grouped).chain(warnings)))
    }
}

impl Query<'_> {
    async fn charges(&self, period: Range<Date>) -> (Vec<Result<Charge, String>>, Option<ProviderError>) {
        if period.is_empty() {
            return (Vec::new(), None);
        }
        let (read, failure) = gather(pages(PROVIDER, None::<String>, |token| self.page(period.clone(), token))).await;
        (read.into_iter().flatten().collect(), failure)
    }

    async fn page(&self, period: Range<Date>, token: Option<String>) -> Result<(Vec<Result<Charge, String>>, Result<Option<Option<String>>, ProviderError>), ProviderError> {
        let interval = DateInterval::builder().start(period.start.to_string()).end(period.end.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "form the Cost Explorer date range"))?;
        let filter = Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(self.account).build()).build();
        let groups = [Dimension::Service, self.detail.clone()].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
        let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
        let (results, next) = match self.detail {
            Dimension::ResourceId => {
                let request = self.client.get_cost_and_usage_with_resources().time_period(interval).granularity(Granularity::Daily).filter(filter);
                let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await;
                let answer = answer.map_err(read_error::<GetCostAndUsageWithResourcesError>("read Cost Explorer usage by resource"))?;
                (answer.results_by_time, answer.next_page_token)
            }
            _ => {
                let request = self.client.get_cost_and_usage().time_period(interval).granularity(Granularity::Daily).filter(filter);
                let answer = request.set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer daily usage"))?;
                (answer.results_by_time, answer.next_page_token)
            }
        };
        let charges = results.iter().flatten().flat_map(|day| day.groups().iter().map(|group| self.charge(day, group))).collect();
        let next = match next.as_deref() {
            Some("") => Err(ProviderError::sdk(PROVIDER, "read the next Cost Explorer page")("AWS returned an empty continuation token")),
            following => Ok(following.map(|cursor| Some(cursor.to_owned()))),
        };
        Ok((charges, next))
    }

    fn charge(&self, day: &ResultByTime, group: &Group) -> Result<Charge, String> {
        let missing = || format!("AWS returned an incomplete Cost Explorer charge for {:?}", group.keys());
        let [service, detail] = group.keys() else { return Err(missing()) };
        let metric = |name: &str| group.metrics().and_then(|metrics| metrics.get(name));
        let amount = |value: &MetricValue| value.amount().ok_or_else(missing)?.parse::<Decimal>().map_err(|error| error.to_string());
        let period_start = day.time_period().ok_or_else(missing)?.start().parse::<Date>().map_err(|error| error.to_string())?;
        let cost = metric(COST).ok_or_else(missing)?;
        let consumed = metric(QUANTITY).and_then(|value| Some((value, value.unit().filter(|unit| !matches!(*unit, "" | "N/A"))?)));
        let named = |text: &String| (!text.is_empty()).then(|| text.clone());
        let (region_id, resource_id) = match self.detail {
            Dimension::ResourceId => (None, named(detail).filter(|id| id != "NoResourceId")),
            _ => (named(detail), None),
        };
        Ok(Charge {
            quantity: consumed.map(|(value, _)| amount(value)).transpose()?,
            unit: consumed.map(|(_, unit)| unit.to_owned()),
            service_name: named(service),
            region_id,
            resource_id,
            estimated: day.estimated(),
            ..Charge::new(period_start, amount(cost)?, cost.unit().filter(|unit| !unit.is_empty()).ok_or_else(missing)?.to_owned())
        })
    }
}
