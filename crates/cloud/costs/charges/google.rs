use core::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_bigquery_v2::client::JobService;
use google_cloud_bigquery_v2::model::QueryRequest;
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::Timestamp;
use jiff::civil::Date;
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Owner, Provider, ProviderError};

use super::{Billing, Charge, ProjectBilling, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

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
        let billing = project.client.open(CloudBilling::builder()).await?;
        let found = billing.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await.map_err(ProviderError::sdk(PROVIDER, "read the project's billing account"))?;
        let account = (!found.billing_account_name.is_empty()).then_some(found.billing_account_name);
        let charges = match table {
            Some(table) => charges(project, &statement(&project.id, table, &period)).await,
            None => vec![Err(PROVIDER.refuse("the billing export", "name its BigQuery table to read charges"))],
        };
        let project_billing = Some(ProjectBilling { project_id: found.project_id, billing_enabled: found.billing_enabled });
        Ok(Statement { project_billing, ..Statement::new(PROVIDER, account, period, charges) })
    }
}

async fn charges(project: &Project, query: &str) -> Vec<Result<Charge, ProviderError>> {
    let listed = pages(PROVIDER, None, async |cursor: Option<(String, String, String)>| {
        let jobs = project.client.open(JobService::builder()).await?;
        let failed = ProviderError::sdk(PROVIDER, "query the billing export");
        let (rows, job, complete, token) = match cursor {
            None => {
                let request = QueryRequest::new().set_query(query).set_use_legacy_sql(false);
                let answer = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(failed)?;
                (answer.rows, answer.job_reference, answer.job_complete, answer.page_token)
            }
            Some((job, location, token)) => {
                let answer = jobs.get_query_results().set_project_id(&project.id).set_job_id(job).set_location(location).set_page_token(token).send().await.map_err(failed)?;
                (answer.rows, answer.job_reference, answer.job_complete, answer.page_token)
            }
        };
        let next = job.filter(|_| complete != Some(true) || !token.is_empty()).map(|job| Some((job.job_id, job.location.unwrap_or_default(), token)));
        Ok((stream::iter(rows).map(|row| charge(&row)), Ok(next)))
    });
    listed.try_flatten().collect().await
}

fn charge(row: &Struct) -> Result<Charge, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = row.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(PROVIDER, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(PROVIDER, unreadable))
}

fn statement(project: &str, table: &str, period: &Range<Date>) -> String {
    let resource = if table.contains("gcp_billing_export_resource_v1") { "resource.global_name" } else { "CAST(NULL AS STRING)" };
    format!(
        "SELECT TO_JSON_STRING(STRUCT(chargePeriodStart, chargeCategory, CAST(SUM(cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(quantity) AS STRING) AS consumedQuantity, consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId)) \
         FROM (SELECT DATE(usage_start_time) AS chargePeriodStart, \
         CASE cost_type WHEN 'tax' THEN 'Tax' WHEN 'adjustment' THEN 'Adjustment' WHEN 'rounding_error' THEN 'Adjustment' ELSE 'Usage' END AS chargeCategory, \
         CAST(cost AS NUMERIC) + IFNULL((SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits)), 0) AS cost, currency AS billingCurrency, \
         CAST(usage.amount_in_pricing_units AS NUMERIC) AS quantity, usage.pricing_unit AS consumedUnit, service.description AS serviceName, sku.id AS skuId, \
         sku.description AS chargeDescription, location.region AS regionId, {resource} AS resourceId, \
         (SELECT ANY_VALUE(value) FROM UNNEST(labels) WHERE key = {key:?}) AS owner, project.id AS subAccountId \
         FROM `{table}` WHERE project.id = {project:?} AND usage_start_time >= TIMESTAMP(\"{start}\") AND usage_start_time < TIMESTAMP(\"{end}\")) \
         GROUP BY chargePeriodStart, chargeCategory, billingCurrency, consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         ORDER BY chargePeriodStart",
        key = Owner::KEY,
        table = table.replace('`', ""),
        start = period.start,
        end = period.end,
    )
}
