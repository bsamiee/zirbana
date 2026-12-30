use core::ops::{ControlFlow, Range};

use async_trait::async_trait;
use futures::{Stream, StreamExt, TryFutureExt, stream, stream::BoxStream};
use google_cloud_bigquery_v2::{
    client::JobService,
    model::{ErrorProto, JobReference, QueryParameter, QueryParameterType, QueryParameterValue, QueryRequest},
};
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::{Timestamp, civil::Date};
use serde::Deserialize;
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Deadline, Limits, Owner, Pending, Provider, ProviderError, Scope};

use super::{Billing, Charge, Entry, ProjectBilling};

// --- [VALUES] --------------------------------------------------------------------------

const QUERY: &str = "query the billing export";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Export {
    pub project: Project,
    pub table: Option<String>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(rename = "billingAccountId")]
    account: Option<String>,
    #[serde(flatten)]
    charge: Charge,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Export {
    fn supplier(&self) -> Provider { Provider::Google }

    fn entries(&self, period: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>> {
        let charges = match &self.table {
            Some(table) => charges(&self.project, table, period).boxed(),
            None => stream::iter([Ok(Entry::Omission("every charge, as nobody named the BigQuery table of the billing export".to_owned()))]).boxed(),
        };
        vec![billing(&self.project).boxed(), charges]
    }
}

fn billing(project: &Project) -> impl Stream<Item = Result<Entry, ProviderError>> + Send + '_ {
    let read = async move {
        let client = project.client.open(CloudBilling::builder()).await?;
        let info = client.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await;
        let info = info.map_err(ProviderError::sdk(Provider::Google, "read the project's billing account"))?;
        let account = Some(info.billing_account_name).filter(|account| !account.is_empty()).map(Entry::Account);
        Ok::<_, ProviderError>(stream::iter(account.into_iter().chain([Entry::Project(ProjectBilling { project_id: info.project_id, billing_enabled: info.billing_enabled })]).map(Ok)))
    };
    read.try_flatten_stream()
}

fn charges(project: &Project, table: &str, period: Range<Date>) -> impl Stream<Item = Result<Entry, ProviderError>> + Send {
    let read = async move {
        let jobs = project.client.open(JobService::builder()).await?;
        let limits = project.limits();
        let timeout = i64::try_from(limits.step.as_millis()).unwrap_or(i64::MAX);
        let request = request(&project.id, table, &period).set_job_timeout_ms(timeout);
        let started = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(ProviderError::sdk(Provider::Google, QUERY))?;
        let (read, next) = match started.job_complete {
            Some(true) => (rows(&started.rows, started.errors), Some(started.page_token).filter(|next| !next.is_empty())),
            Some(false) | None => (Vec::new(), Some(String::new())),
        };
        let further = match next {
            None => stream::empty().left_stream(),
            Some(next) => {
                let job = started.job_reference.ok_or_else(|| ProviderError::incomplete(Provider::Google, "the query of the billing export"))?;
                let location = job.location.clone().unwrap_or(started.location);
                pages(Provider::Google, next, move |token| page(limits, jobs.clone(), job.clone(), location.clone(), token).map_ok(|(rows, next)| (rows, Ok(next)))).right_stream()
            }
        };
        Ok(stream::iter(read).map(Ok).chain(further))
    };
    read.try_flatten_stream().flat_map(|row| {
        stream::iter(match row.flatten() {
            Ok(Row { charge: Charge { sub_account_id: None, description, .. }, .. }) =>
                vec![Ok(Entry::Omission(format!("{}, which the billing account pays for no project", description.unwrap_or_default())))],
            Ok(Row { account, charge }) => account.map(|id| Entry::Account(format!("billingAccounts/{id}"))).into_iter().chain([Entry::Charge(charge)]).map(Ok).collect(),
            Err(error) => vec![Err(error)],
        })
    })
}

async fn page(limits: Limits, jobs: JobService, job: JobReference, location: String, token: String) -> Result<(Vec<Result<Row, ProviderError>>, Option<String>), ProviderError> {
    let unfinished = || {
        let reason = format!("BigQuery was still running the query after {:?}. A shorter period reads less of the export", limits.step);
        ProviderError::sdk(Provider::Google, QUERY)(reason)
    };
    let observe = async || {
        let results = jobs.get_query_results().set_project_id(&job.project_id).set_job_id(&job.job_id).set_location(&location).set_page_token(&token);
        let answer = results.send().await.map_err(ProviderError::sdk(Provider::Google, QUERY))?;
        match answer.job_complete {
            Some(true) => Ok(ControlFlow::Break(answer)),
            Some(false) => Ok(ControlFlow::Continue(Pending { reason: unfinished(), after: None })),
            None => Err(ProviderError::incomplete(Provider::Google, "the billing query status")),
        }
    };
    let answer = Deadline::with(limits.step, limits.pauses).poll(observe, |last| last.unwrap_or_else(unfinished)).await?;
    Ok((rows(&answer.rows, answer.errors), Some(answer.page_token).filter(|next| !next.is_empty())))
}

fn rows(cells: &[Struct], errors: Vec<ErrorProto>) -> Vec<Result<Row, ProviderError>> {
    let failures = errors.into_iter().map(|error| Err(ProviderError::sdk(Provider::Google, QUERY)(format!("{}: {}", error.reason, error.message))));
    cells.iter().map(row).chain(failures).collect()
}

fn row(cells: &Struct) -> Result<Row, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = cells.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(Provider::Google, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(Provider::Google, unreadable))
}

fn request(project: &str, table: &str, period: &Range<Date>) -> QueryRequest {
    let table = table.replace('`', "");
    let resource = if table.contains(".gcp_billing_export_resource_") { "COALESCE(resource.global_name, resource.name)" } else { "CAST(NULL AS STRING)" };
    let partitions = if table.contains(".gcp_billing_export_") { "AND _PARTITIONTIME >= TIMESTAMP_SUB(TIMESTAMP(@first_day), INTERVAL 1 DAY) " } else { "" };
    let query = format!(
        "SELECT TO_JSON_STRING(charge) FROM (\
         SELECT billingAccountId, chargePeriodStart, share.category AS chargeCategory, CAST(SUM(share.cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(share.quantity) AS STRING) AS consumedQuantity, share.unit AS consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         FROM (SELECT billing_account_id AS billingAccountId, DATE(usage_start_time) AS chargePeriodStart, \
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
    QueryRequest::new().set_query(query).set_use_legacy_sql(false).set_parameter_mode("NAMED").set_query_parameters(days.into_iter().chain(names))
}
