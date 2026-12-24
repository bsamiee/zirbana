use core::ops::Range;

use async_trait::async_trait;
use google_cloud_bigquery_v2::client::JobService;
use google_cloud_bigquery_v2::model::QueryRequest;
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_wkt::Struct;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::google::Project;
use zirbana_accounts::http::{gather, pages, parse};
use zirbana_accounts::{Owner, Provider, ProviderError};

use super::{Billing, Charge, ChargeCategory, ProjectBilling, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Export {
    pub project: Project,
    pub table: Option<String>,
}

#[derive(Deserialize)]
struct Row {
    day: Date,
    kind: Option<String>,
    cost: Decimal,
    currency: String,
    quantity: Option<Decimal>,
    unit: Option<String>,
    service: Option<String>,
    sku: Option<String>,
    description: Option<String>,
    region: Option<String>,
    resource: Option<String>,
    owner: Option<String>,
    project: Option<String>,
}

impl From<Row> for Charge {
    fn from(row: Row) -> Self {
        Self {
            category: match row.kind.as_deref() {
                Some("tax") => ChargeCategory::Tax,
                Some("adjustment" | "rounding_error") => ChargeCategory::Adjustment,
                _ => ChargeCategory::Usage,
            },
            quantity: row.quantity,
            unit: row.unit,
            service_name: row.service,
            region_id: row.region,
            sku_id: row.sku,
            resource_id: row.resource,
            owner: row.owner.map(Owner::from),
            sub_account_id: row.project,
            description: row.description,
            ..Self::new(row.day, row.cost, row.currency)
        }
    }
}

enum Results {
    Start,
    Follow { job: String, location: String, token: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Export {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let Self { project, table } = self;
        let billing = project.client.open(CloudBilling::builder()).await?;
        let found = billing.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await.map_err(ProviderError::sdk(PROVIDER, "read the project's billing account"))?;
        let account = (!found.billing_account_name.is_empty()).then_some(found.billing_account_name);
        let (rows, failure) = match table {
            Some(table) => charges(project, table, &period).await,
            None => (vec![Err("Google Cloud charges are read from the billing export. Name its BigQuery table".to_owned())], None),
        };
        let project_billing = Some(ProjectBilling { project_id: found.project_id, billing_enabled: found.billing_enabled });
        Ok(Statement { project_billing, ..Statement::new(PROVIDER, account, period, rows.into_iter().chain(failure.map(|error| Err(error.to_string())))) })
    }
}

async fn charges(project: &Project, table: &str, period: &Range<Date>) -> (Vec<Result<Charge, String>>, Option<ProviderError>) {
    let query = statement(&project.id, table, period);
    let listed = pages(PROVIDER, None, async |cursor: Option<(String, String, String)>| {
        let results = cursor.map_or(Results::Start, |(job, location, token)| Results::Follow { job, location, token });
        read(project, &query, results).await
    });
    let (pages, failure) = gather(listed).await;
    (pages.into_iter().flatten().collect(), failure)
}

async fn read(project: &Project, query: &str, results: Results) -> Result<(Vec<Result<Charge, String>>, Result<Option<Option<(String, String, String)>>, ProviderError>), ProviderError> {
    let jobs = project.client.open(JobService::builder()).await?;
    let failed = ProviderError::sdk(PROVIDER, "query the billing export");
    let (rows, job, complete, token) = match results {
        Results::Start => {
            let request = QueryRequest::new().set_query(query).set_use_legacy_sql(false);
            let answer = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(failed)?;
            (answer.rows, answer.job_reference, answer.job_complete, answer.page_token)
        }
        Results::Follow { job, location, token } => {
            let answer = jobs.get_query_results().set_project_id(&project.id).set_job_id(job).set_location(location).set_page_token(token).send().await.map_err(failed)?;
            (answer.rows, answer.job_reference, answer.job_complete, answer.page_token)
        }
    };
    let next = match (job, complete.unwrap_or_default(), token) {
        (Some(job), complete, token) if !complete || !token.is_empty() => Some(Some((job.job_id, job.location.unwrap_or_default(), token))),
        _ => None,
    };
    Ok((rows.iter().map(decode).collect(), Ok(next)))
}

fn decode(row: &Struct) -> Result<Charge, String> {
    let cell = row.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| "the billing export returned an empty row".to_owned())?;
    parse::<Row>(cell.as_bytes()).map(Charge::from).map_err(|error| format!("a billing export row could not be read: {error}"))
}

fn statement(project: &str, table: &str, period: &Range<Date>) -> String {
    let resource = if table.contains("gcp_billing_export_resource_v1") { "resource.global_name" } else { "CAST(NULL AS STRING)" };
    format!(
        "SELECT TO_JSON_STRING(STRUCT(day, kind, CAST(SUM(cost) AS STRING) AS cost, currency, CAST(SUM(quantity) AS STRING) AS quantity, unit, \
         service, sku, description, region, resource, owner, project)) \
         FROM (SELECT DATE(usage_start_time) AS day, cost_type AS kind, \
         CAST(cost AS NUMERIC) + IFNULL((SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits)), 0) AS cost, currency, \
         CAST(usage.amount_in_pricing_units AS NUMERIC) AS quantity, usage.pricing_unit AS unit, service.description AS service, sku.id AS sku, sku.description AS description, \
         location.region AS region, {resource} AS resource, (SELECT ANY_VALUE(value) FROM UNNEST(labels) WHERE key = {key:?}) AS owner, project.id AS project \
         FROM `{table}` WHERE project.id = {project:?} AND usage_start_time >= TIMESTAMP(\"{start}\") AND usage_start_time < TIMESTAMP(\"{end}\")) \
         GROUP BY day, kind, currency, unit, service, sku, description, region, resource, owner, project ORDER BY day",
        key = Owner::KEY,
        table = table.replace('`', ""),
        start = period.start,
        end = period.end,
    )
}
