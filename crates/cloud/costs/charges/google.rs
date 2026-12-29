use core::ops::{ControlFlow, Range};

use async_trait::async_trait;
use futures::{StreamExt, future::join, stream};
use google_cloud_bigquery_v2::{
    client::JobService,
    model::{ErrorProto, QueryRequest},
};
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use itertools::Itertools;
use jiff::{Timestamp, ToSpan, civil::Date};
use serde::Deserialize;
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Deadline, Owner, Pending, Provider, ProviderError, STEP_LIMIT};

use super::{Billing, Charge, ProjectBilling, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Export {
    pub project: Project,
    pub table: Option<String>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "billingAccountId")]
    account: Option<String>,
    #[serde(flatten)]
    charge: Charge,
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
            let limit = i64::try_from(STEP_LIMIT.as_millis()).unwrap_or(i64::MAX);
            let request = QueryRequest::new().set_query(query(&project.id, table, &period)).set_use_legacy_sql(false).set_job_timeout_ms(limit);
            let response = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(&failed)?;
            let read = async |token: &str| {
                let job = response.job_reference.as_ref().ok_or_else(|| ProviderError::incomplete(Provider::Google, "the query of the billing export"))?;
                let results = jobs.get_query_results().set_project_id(&job.project_id).set_job_id(&job.job_id).set_location(job.location.as_deref().unwrap_or(&response.location));
                results.set_page_token(token).send().await.map_err(&failed)
            };
            let unfinished = || {
                let reason = format!("BigQuery was still running the query after {} minutes. A shorter period reads less of the export", STEP_LIMIT.as_secs() / 60);
                ProviderError::sdk(Provider::Google, "query the billing export")(reason)
            };
            let observe = async || {
                let answer = read("").await?;
                match answer.job_complete {
                    Some(true) => Ok(ControlFlow::Break((answer.rows, answer.errors, answer.page_token))),
                    Some(false) => Ok(ControlFlow::Continue(Pending { reason: unfinished(), after: None })),
                    None => Err(ProviderError::incomplete(Provider::Google, "the billing query status")),
                }
            };
            let (rows, errors, token) = match response.job_complete {
                Some(true) => (response.rows, response.errors, response.page_token),
                _ => Deadline::after(STEP_LIMIT).poll(observe, |last| last.unwrap_or_else(unfinished)).await?,
            };
            let following = (!token.is_empty()).then(|| {
                pages(Provider::Google, token, async |page: String| {
                    let answer = read(&page).await?;
                    Ok((entries(answer.rows, answer.errors), Ok(Some(answer.page_token).filter(|next| !next.is_empty()))))
                })
            });
            let rows = stream::iter(entries(rows, errors)).chain(stream::iter(following).flatten().map(Result::flatten));
            Ok::<_, ProviderError>(rows.collect::<Vec<_>>().await)
        };
        let (billing, charges) = Box::pin(join(billing, export)).await;
        let (account, project_billing, billing_failure) = match billing {
            Ok(info) => (Some(info.billing_account_name), Some(ProjectBilling { project_id: info.project_id, billing_enabled: info.billing_enabled }), None),
            Err(error) => (None, None, Some(error)),
        };
        let charges = charges.unwrap_or_else(|error| vec![Err(error)]);
        let accounts = charges.iter().filter_map(|item| item.as_ref().ok()?.account.as_deref()).filter(|id| !id.is_empty()).unique().collect::<Vec<_>>();
        let (account, mixed) = match accounts.as_slice() {
            [] => (account.filter(|account| !account.is_empty()), None),
            [id] => (Some(format!("billingAccounts/{id}")), None),
            ids => (None, Some(Provider::Google.refuse(format_args!("billing accounts {}", ids.iter().format(", ")), "the export spans multiple billing accounts"))),
        };
        let charges = charges.into_iter().map(|item| item.map(|entry| entry.charge)).chain([billing_failure, mixed].into_iter().flatten().map(Err));
        Ok(Statement { project_billing, ..Statement::new(Provider::Google, account, period, charges) })
    }
}

fn entries(rows: Vec<Struct>, errors: Vec<ErrorProto>) -> impl Iterator<Item = Result<Entry, ProviderError>> {
    let warnings = errors.into_iter().map(|error| Err(ProviderError::sdk(Provider::Google, "query the billing export")(format!("{}: {}", error.reason, error.message))));
    rows.into_iter().map(|row| charge(&row)).chain(warnings)
}

fn charge(row: &Struct) -> Result<Entry, ProviderError> {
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
         SELECT billingAccountId, chargePeriodStart, share.category AS chargeCategory, CAST(SUM(share.cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(share.quantity) AS STRING) AS consumedQuantity, share.unit AS consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         FROM (SELECT billing_account_id AS billingAccountId, DATE(usage_start_time) AS chargePeriodStart, \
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
