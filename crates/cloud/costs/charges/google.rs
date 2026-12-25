use core::ops::Range;

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_bigquery_v2::client::JobService;
use google_cloud_bigquery_v2::model::QueryRequest;
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{gather, pages, parse};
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
        let billing = async {
            let billing = project.client.open(CloudBilling::builder()).await?;
            billing.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await.map_err(ProviderError::sdk(PROVIDER, "read the project's billing account"))
        };
        let exported = async {
            let table = table.as_deref().ok_or_else(|| PROVIDER.refuse("the billing export", "name its BigQuery table to read charges"))?;
            charges(project, &query(&project.id, table, &period)).await
        };
        let ((billed, unread), charges) = Box::pin(join(gather(stream::once(billing)), exported)).await;
        let billed = billed.into_iter().next().map(|found| (found.billing_account_name, ProjectBilling { project_id: found.project_id, billing_enabled: found.billing_enabled }));
        let (account, project_billing) = billed.unzip();
        let charges = charges.unwrap_or_else(|error| vec![Err(error)]).into_iter().chain(unread.map(Err));
        Ok(Statement { project_billing, ..Statement::new(PROVIDER, account.filter(|account| !account.is_empty()), period, charges) })
    }
}

async fn charges(project: &Project, query: &str) -> Result<Vec<Result<Charge, ProviderError>>, ProviderError> {
    let jobs = project.client.open(JobService::builder()).await?;
    let failed = ProviderError::sdk(PROVIDER, "query the billing export");
    let request = QueryRequest::new().set_query(query).set_use_legacy_sql(false);
    let begun = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(&failed)?;
    let job = begun.job_reference.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the query of the billing export"))?;
    let results = jobs.get_query_results().set_project_id(&project.id).set_job_id(job.job_id).set_location(job.location.unwrap_or_default());
    let listed = pages(PROVIDER, (0_u32, String::new()), async |(look, token)| {
        let answer = results.clone().set_page_token(&token).send().await.map_err(&failed)?;
        let is_finished = answer.job_complete == Some(true);
        let next = if is_finished { Some((look, answer.page_token)).filter(|(_, next)| !next.is_empty()) } else { Some((look + 1, token)) };
        Ok((stream::iter(answer.rows).map(|row| charge(&row)), Ok(next)))
    });
    Ok(listed.try_flatten().collect().await)
}

fn charge(row: &Struct) -> Result<Charge, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = row.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(PROVIDER, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(PROVIDER, unreadable))
}

fn query(project: &str, table: &str, period: &Range<Date>) -> String {
    let table = table.replace('`', "");
    let resource = if table.contains(".gcp_billing_export_resource_") { "COALESCE(resource.global_name, resource.name)" } else { "CAST(NULL AS STRING)" };
    let arrived = if table.contains(".gcp_billing_export_") { format!("AND _PARTITIONTIME >= TIMESTAMP(\"{}\") ", period.start.saturating_sub(1.day())) } else { String::new() };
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
         FROM `{table}` WHERE project.id = {project:?} {arrived}AND usage_start_time >= TIMESTAMP(\"{start}\") AND usage_start_time < TIMESTAMP(\"{end}\")), \
         UNNEST([STRUCT(category AS category, cost AS cost, quantity AS quantity, unit AS unit), STRUCT('Credit', promotion, CAST(NULL AS NUMERIC), CAST(NULL AS STRING))]) AS share \
         WHERE share.cost IS NOT NULL GROUP BY ALL) AS charge",
        key = Owner::KEY,
        start = period.start,
        end = period.end,
    )
}
