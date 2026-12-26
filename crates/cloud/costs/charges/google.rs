use core::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, future::join};
use google_cloud_bigquery_v2::{client::JobService, model::QueryRequest};
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::{Timestamp, ToSpan, civil::Date};
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Owner, Provider, ProviderError};

use super::{Billing, Charge, ProjectBilling, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Export {
    pub project: Project,
    pub table: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Export {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let Self { project, table } = self;
        let billing = async {
            let billing = project.client.open(CloudBilling::builder()).await?;
            billing.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await.map_err(ProviderError::sdk(Provider::Google, "read the project's billing account"))
        };
        let export = async {
            let table = table.as_deref().ok_or_else(|| Provider::Google.refuse("the billing export", "name its BigQuery table to read charges"))?;
            let jobs = project.client.open(JobService::builder()).await?;
            let failed = ProviderError::sdk(Provider::Google, "query the billing export");
            let request = QueryRequest::new().set_query(query(&project.id, table, &period)).set_use_legacy_sql(false);
            let response = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(&failed)?;
            let job = response.job_reference.ok_or_else(|| ProviderError::incomplete(Provider::Google, "the query of the billing export"))?;
            let results = jobs.get_query_results().set_project_id(&project.id).set_job_id(job.job_id).set_location(job.location.unwrap_or_default());
            let rows = pages(Provider::Google, (0_u32, String::new()), async |(polls, token)| {
                let answer = results.clone().set_page_token(&token).send().await.map_err(&failed)?;
                let next = if answer.job_complete == Some(true) { (!answer.page_token.is_empty()).then_some((polls, answer.page_token)) } else { Some((polls + 1, token)) };
                Ok((answer.rows, Ok(next)))
            });
            Ok::<_, ProviderError>(rows.map(|row| charge(&row?)).collect::<Vec<_>>().await)
        };
        let (billing, charges) = Box::pin(join(billing, export)).await;
        let (account, project_billing, billing_failure) = match billing {
            Ok(info) => (Some(info.billing_account_name), Some(ProjectBilling { project_id: info.project_id, billing_enabled: info.billing_enabled }), None),
            Err(error) => (None, None, Some(error)),
        };
        let charges = charges.unwrap_or_else(|error| vec![Err(error)]).into_iter().chain(billing_failure.map(Err));
        Ok(Statement { project_billing, ..Statement::new(Provider::Google, account.filter(|account| !account.is_empty()), period, charges) })
    }
}

fn charge(row: &Struct) -> Result<Charge, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = row.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(Provider::Google, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(Provider::Google, unreadable))
}

fn query(project: &str, table: &str, period: &Range<Date>) -> String {
    let table = table.replace('`', "");
    let resource = if table.contains(".gcp_billing_export_resource_") { "COALESCE(resource.global_name, resource.name)" } else { "CAST(NULL AS STRING)" };
    let partitions = if table.contains(".gcp_billing_export_") { format!("AND _PARTITIONTIME >= TIMESTAMP(\"{}\") ", period.start.saturating_sub(1.day())) } else { String::new() };
    format!(
        "SELECT TO_JSON_STRING(charge) FROM (\
         SELECT chargePeriodStart, share.category AS chargeCategory, CAST(SUM(share.cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(share.quantity) AS STRING) AS consumedQuantity, share.unit AS consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         FROM (SELECT DATE(usage_start_time) AS chargePeriodStart, \
         CASE cost_type WHEN 'tax' THEN 'Tax' WHEN 'adjustment' THEN 'Adjustment' WHEN 'rounding_error' THEN 'Adjustment' ELSE 'Usage' END AS category, \
         CAST(cost AS NUMERIC) + IFNULL((SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE IFNULL(type, '') NOT IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')), 0) AS cost, \
         (SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE type IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')) AS promotion, \
         CAST(usage.amount_in_pricing_units AS NUMERIC) AS quantity, usage.pricing_unit AS unit, currency AS billingCurrency, service.description AS serviceName, sku.id AS skuId, \
         sku.description AS chargeDescription, location.region AS regionId, {resource} AS resourceId, \
         (SELECT ANY_VALUE(value) FROM UNNEST(labels) WHERE key = {key:?}) AS owner, project.id AS subAccountId \
         FROM `{table}` WHERE project.id = {project:?} {partitions}AND usage_start_time >= TIMESTAMP(\"{start}\") AND usage_start_time < TIMESTAMP(\"{end}\")), \
         UNNEST([STRUCT(category AS category, cost AS cost, quantity AS quantity, unit AS unit), STRUCT('Credit', promotion, CAST(NULL AS NUMERIC), CAST(NULL AS STRING))]) AS share \
         WHERE share.cost IS NOT NULL GROUP BY ALL) AS charge",
        key = Owner::KEY,
        start = period.start,
        end = period.end,
    )
}
