use core::ops::{ControlFlow, Range};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream::BoxStream};
use google_cloud_bigquery_v2::{
    builder::job_service::GetQueryResults,
    client::JobService,
    model::{Job, JobConfiguration, JobConfigurationQuery, JobReference, QueryParameter, QueryParameterType, QueryParameterValue},
};
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::{Timestamp, civil::Date};
use zirbana_accounts::google::{PROVIDER, Project};
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Deadline, Limits, Owner, Pending, ProviderError, Refusal, Scope};

use super::{Billing, Charge};

// --- [VALUES] --------------------------------------------------------------------------

const QUERY: &str = "query the billing export";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Export {
    pub project: Project,
    pub table: Option<String>,
}

#[async_trait]
impl Billing for Export {
    fn charges(&self, period: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        const UNNAMED: Refusal = Refusal::Unsupported("nobody named the BigQuery table of the billing export");
        const OTHER_EXPORT: Refusal = Refusal::Unsupported("a FOCUS export has other columns. Name the detailed one, `gcp_billing_export_resource_v1_…`, or `gcp_billing_export_v1_…`");
        const UNOWNED: Refusal = Refusal::Unsupported("the billing account pays for it, and no project does");
        let read = async move {
            let table = self.table.as_deref().ok_or_else(|| PROVIDER.refuse("the charges of a period", UNNAMED))?;
            (!table.contains(".gcp_billing_export_focus_")).ok_or_else(|| PROVIDER.refuse(table, OTHER_EXPORT))?;
            let Project { id, client, .. } = &self.project;
            let (jobs, limits) = (client.open(JobService::builder()).await?, self.project.limits());
            let within = i64::try_from(limits.step.as_millis()).unwrap_or(i64::MAX);
            let query = Job::new().set_configuration(JobConfiguration::new().set_query(query(id, table, &period)).set_job_timeout_ms(within));
            let started = jobs.insert_job().set_project_id(id).set_job(query).send().await.map_err(ProviderError::sdk(PROVIDER, QUERY))?;
            let JobReference { project_id, job_id, location, .. } = started.job_reference.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the query of the billing export"))?;
            let results = jobs.get_query_results().set_project_id(project_id).set_job_id(job_id).set_location(location.unwrap_or_default());
            Ok(pages(PROVIDER, String::new(), move |token| page(limits, results.clone().set_page_token(token)).map_ok(|(rows, next)| (rows, Ok(next)))))
        };
        let owned = |charge: Charge| match charge {
            Charge { sub_account_id: None, description, .. } => Err(PROVIDER.refuse(format_args!("the charge {}", description.unwrap_or_default()), UNOWNED)),
            charge => Ok(charge),
        };
        read.try_flatten_stream().map(move |row| row.flatten().and_then(owned)).boxed()
    }

    async fn billing_account_id(&self) -> Result<Option<String>, ProviderError> {
        const DISABLED: Refusal = Refusal::Unsupported("no open billing account pays for it, so it cannot use paid services");
        let client = self.project.client.open(CloudBilling::builder()).await?;
        let info = client.get_project_billing_info().set_name(format!("projects/{}", self.project.id)).send().await;
        let info = info.map_err(ProviderError::sdk(PROVIDER, "read the project's billing account"))?;
        info.billing_enabled.then_some(info.billing_account_name).ok_or_else(|| PROVIDER.refuse(format_args!("the project {}", info.project_id), DISABLED)).map(Some)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn page(limits: Limits, results: GetQueryResults) -> Result<(Vec<Result<Charge, ProviderError>>, Option<String>), ProviderError> {
    let unfinished = || {
        let reason = format!("BigQuery was still running the query after {:?}. A shorter period reads less of the export", limits.step);
        ProviderError::sdk(PROVIDER, QUERY)(reason)
    };
    let observe = async || {
        let answer = results.clone().send().await.map_err(ProviderError::sdk(PROVIDER, QUERY))?;
        Ok(if answer.job_complete == Some(true) { ControlFlow::Break(answer) } else { ControlFlow::Continue(Pending { reason: unfinished(), after: None }) })
    };
    let answer = Deadline::with(limits.step, limits.pauses).poll(observe, |last| last.unwrap_or_else(unfinished)).await?;
    let failures = answer.errors.into_iter().map(|error| Err(ProviderError::sdk(PROVIDER, QUERY)(format!("{}: {}", error.reason, error.message))));
    Ok((answer.rows.iter().map(row).chain(failures).collect(), Some(answer.page_token).filter(|next| !next.is_empty())))
}

fn row(cells: &Struct) -> Result<Charge, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = cells.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(PROVIDER, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(PROVIDER, unreadable))
}

fn query(project: &str, table: &str, period: &Range<Date>) -> JobConfigurationQuery {
    let table = table.replace('`', "");
    let resource = if table.contains(".gcp_billing_export_resource_") { "COALESCE(resource.global_name, resource.name)" } else { "CAST(NULL AS STRING)" };
    let partitions = if table.contains(".gcp_billing_export_") { "AND _PARTITIONTIME >= TIMESTAMP_SUB(TIMESTAMP(@first_day), INTERVAL 1 DAY) " } else { "" };
    let query = format!(
        "SELECT TO_JSON_STRING(charge) FROM (\
         SELECT billingAccountId, chargePeriodStart, share.category AS chargeCategory, CAST(SUM(share.cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(share.quantity) AS STRING) AS consumedQuantity, share.unit AS consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         FROM (SELECT CONCAT('billingAccounts/', billing_account_id) AS billingAccountId, DATE(usage_start_time) AS chargePeriodStart, \
         CASE cost_type WHEN 'tax' THEN 'Tax' WHEN 'adjustment' THEN 'Adjustment' WHEN 'rounding_error' THEN 'Adjustment' ELSE 'Usage' END AS category, \
         CAST(cost AS NUMERIC) + IFNULL((SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE IFNULL(type, '') NOT IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')), 0) AS cost, \
         (SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE type IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')) AS promotion, \
         CAST(usage.amount_in_pricing_units AS NUMERIC) AS quantity, usage.pricing_unit AS unit, currency AS billingCurrency, service.description AS serviceName, sku.id AS skuId, \
         sku.description AS chargeDescription, location.region AS regionId, {resource} AS resourceId, \
         (SELECT ANY_VALUE(value) FROM UNNEST(labels) WHERE key = @owner_label) AS owner, project.id AS subAccountId \
         FROM `{table}` WHERE (project.id = @project OR project.id IS NULL) {partitions}AND usage_start_time >= TIMESTAMP(@first_day) AND usage_start_time < TIMESTAMP(@end_day)), \
         UNNEST([STRUCT(category AS category, cost AS cost, quantity AS quantity, unit AS unit), STRUCT('Credit', promotion, CAST(NULL AS NUMERIC), CAST(NULL AS STRING))]) AS share \
         WHERE share.cost IS NOT NULL AND (subAccountId IS NOT NULL OR share.cost != 0) GROUP BY ALL) AS charge"
    );
    let parameter = |name: &str, kind: &str, value: &str| {
        let (kind, value) = (QueryParameterType::new().set_type(kind), QueryParameterValue::new().set_value(value));
        QueryParameter::new().set_name(name).set_parameter_type(kind).set_parameter_value(value)
    };
    let days = [("first_day", period.start), ("end_day", period.end)].map(|(name, day)| parameter(name, "DATE", &day.to_string()));
    let names = [("project", project), ("owner_label", Owner::KEY)].map(|(name, text)| parameter(name, "STRING", text));
    JobConfigurationQuery::new().set_query(query).set_use_legacy_sql(false).set_parameter_mode("NAMED").set_query_parameters(days.into_iter().chain(names))
}
