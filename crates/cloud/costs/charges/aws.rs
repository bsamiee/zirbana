use core::ops::Range;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::operation::get_cost_and_usage::builders::GetCostAndUsageFluentBuilder;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, GroupDefinition, GroupDefinitionType};
use aws_types::SdkConfig;
use jiff::civil::Date;
use zirbana_accounts::aws::{account_id, read_error};
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{BillingProvider, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const METRIC: &str = "UnblendedCost";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub config: SdkConfig,
}

#[async_trait]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Aws }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let provider = Provider::Aws;
        let account = account_id(&self.config).await?;
        let interval = DateInterval::builder().start(period.start.to_string()).end(period.end.to_string()).build().map_err(ProviderError::sdk(provider, "form the Cost Explorer date range"))?;
        let filter = Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(&account).build()).build();
        let group = |dimension: Dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build();
        let request = Client::new(&self.config)
            .get_cost_and_usage()
            .time_period(interval)
            .granularity(Granularity::Daily)
            .filter(filter)
            .group_by(group(Dimension::Service))
            .group_by(group(Dimension::Region))
            .metrics(METRIC);
        let rows = pages(provider, None::<String>, |token| read_page(request.clone(), token));
        Ok(Statement::new(provider, Some(account), period, gather(rows).await))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read_page(request: GetCostAndUsageFluentBuilder, token: Option<String>) -> Result<(Vec<Result<Charge, String>>, Result<Option<Option<String>>, ProviderError>), ProviderError> {
    let response = request.set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer daily usage"))?;
    let charges = response.results_by_time().iter().flat_map(|time| {
        time.groups().iter().map(move |dimension| {
            let missing = || format!("AWS returned an incomplete Cost Explorer charge for {:?}", dimension.keys());
            let period_start = time.time_period().ok_or_else(missing)?.start().parse::<Date>().map_err(|error| error.to_string())?;
            let [service, region] = dimension.keys() else { return Err(missing()) };
            let value = dimension.metrics().and_then(|metrics| metrics.get(METRIC)).ok_or_else(missing)?;
            let billed_cost = value.amount().ok_or_else(missing)?.parse().map_err(|error: rust_decimal::Error| error.to_string())?;
            Ok(Charge {
                period_start,
                billed_cost,
                billing_currency: value.unit().filter(|unit| !unit.is_empty()).ok_or_else(missing)?.to_owned(),
                service_name: (!service.is_empty()).then(|| service.clone()),
                region_id: (!region.is_empty()).then(|| region.clone()),
                sku_id: None,
                resource_id: None,
                resource_group: None,
                sub_account_id: None,
                description: None,
                estimated: time.estimated(),
            })
        })
    });
    let next = match response.next_page_token() {
        Some("") => Err(ProviderError::sdk(Provider::Aws, "read the next Cost Explorer page")("AWS returned an empty continuation token")),
        following => Ok(following.map(|cursor| Some(cursor.to_owned()))),
    };
    Ok((charges.collect(), next))
}
