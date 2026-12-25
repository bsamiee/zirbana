use core::ops::Range;

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_bigquery_v2::client::{JobService, TableService};
use google_cloud_bigquery_v2::model::QueryRequest;
use google_cloud_bigquery_v2::model::get_table_request::TableMetadataView;
use google_cloud_billing_v1::client::CloudBilling;
use google_cloud_billing_v1::model::ProjectBillingInfo;
use google_cloud_wkt::Struct;
use itertools::Itertools;
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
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
        let exported = async {
            match table {
                Some(table) => charges(project, table, &period).await,
                None => vec![Err(PROVIDER.refuse("the billing export", "name its BigQuery table to read charges"))],
            }
        };
        let (found, charges) = join(billing(project), exported).await;
        let (project_billing, account, unread) = match found {
            Ok(found) => {
                let project_billing = ProjectBilling { project_id: found.project_id, billing_enabled: found.billing_enabled };
                (Some(project_billing), Some(found.billing_account_name).filter(|account| !account.is_empty()), None)
            }
            Err(error) => (None, None, Some(Err(error))),
        };
        Ok(Statement { project_billing, ..Statement::new(PROVIDER, account, period, charges.into_iter().chain(unread)) })
    }
}

async fn billing(project: &Project) -> Result<ProjectBillingInfo, ProviderError> {
    let billing = project.client.open(CloudBilling::builder()).await?;
    billing.get_project_billing_info().set_name(format!("projects/{}", project.id)).send().await.map_err(ProviderError::sdk(PROVIDER, "read the project's billing account"))
}

async fn charges(project: &Project, table: &str, period: &Range<Date>) -> Vec<Result<Charge, ProviderError>> {
    let listed = pages(PROVIDER, None, async |cursor: Option<(String, String, String)>| {
        let jobs = project.client.open(JobService::builder()).await?;
        let failed = ProviderError::sdk(PROVIDER, "query the billing export");
        let (rows, job, is_finished, token) = match cursor {
            None => {
                let request = QueryRequest::new().set_query(query(project, table, period).await?).set_use_legacy_sql(false);
                let begun = jobs.query().set_project_id(&project.id).set_query_request(request).send().await.map_err(failed)?;
                (begun.rows, begun.job_reference, begun.job_complete == Some(true), begun.page_token)
            }
            Some((job, location, token)) => {
                let request = jobs.get_query_results().set_project_id(&project.id).set_job_id(job).set_location(location).set_page_token(token);
                let finished = loop {
                    match request.clone().send().await.map_err(&failed)? {
                        answer if answer.job_complete == Some(true) => break answer,
                        _ => {}
                    }
                };
                (finished.rows, finished.job_reference, true, finished.page_token)
            }
        };
        let unnamed = || ProviderError::incomplete(PROVIDER, "the query of the billing export");
        let next = (!is_finished || !token.is_empty()).then(|| job.map(|job| Some((job.job_id, job.location.unwrap_or_default(), token))).ok_or_else(unnamed));
        Ok((stream::iter(rows).map(|row| charge(&row)), next.transpose()))
    });
    listed.try_flatten().collect().await
}

fn charge(row: &Struct) -> Result<Charge, ProviderError> {
    let unreadable = "read a billing export row";
    let cell = row.get("f").and_then(|cells| cells.get(0)?.get("v")?.as_str()).ok_or_else(|| ProviderError::sdk(PROVIDER, unreadable)("the row is empty"))?;
    parse(cell.as_bytes()).map_err(ProviderError::sdk(PROVIDER, unreadable))
}

async fn query(project: &Project, table: &str, period: &Range<Date>) -> Result<String, ProviderError> {
    let table = table.replace('`', "");
    let (owner, dataset, name) = match table.rsplitn(3, '.').collect::<Vec<_>>().as_slice() {
        [name, dataset, owner] => Ok((*owner, *dataset, *name)),
        [name, dataset] => Ok((project.id.as_str(), *dataset, *name)),
        _ => Err(PROVIDER.refuse(&table, "name the table with its dataset, as project.dataset.table")),
    }?;
    let tables = project.client.open(TableService::builder()).await?;
    let request = tables.get_table().set_project_id(owner).set_dataset_id(dataset).set_table_id(name).set_view(TableMetadataView::Basic);
    let export = request.send().await.map_err(ProviderError::sdk(PROVIDER, "describe the billing export's table"))?;
    let arrived = match export.time_partitioning {
        Some(partitioning) if partitioning.field.is_none() => format!("AND _PARTITIONTIME >= TIMESTAMP(\"{}\") ", period.start.saturating_sub(1.day())),
        _ => String::new(),
    };
    let columns = export.schema.map_or_default(|schema| schema.fields).into_iter().filter(|column| column.name == "resource").flat_map(|column| column.fields).collect::<Vec<_>>();
    let names = ["global_name", "name"].into_iter().filter(|named| columns.iter().any(|column| column.name == *named)).map(|named| format!("resource.{named}"));
    let resource = names.chain(["CAST(NULL AS STRING)".to_owned()]).join(", ");
    Ok(format!(
        "SELECT TO_JSON_STRING(charge) FROM (\
         SELECT chargePeriodStart, share.category AS chargeCategory, CAST(SUM(share.cost) AS STRING) AS billedCost, billingCurrency, \
         CAST(SUM(share.quantity) AS STRING) AS consumedQuantity, share.unit AS consumedUnit, serviceName, skuId, chargeDescription, regionId, resourceId, owner, subAccountId \
         FROM (SELECT DATE(usage_start_time) AS chargePeriodStart, \
         CASE cost_type WHEN 'tax' THEN 'Tax' WHEN 'adjustment' THEN 'Adjustment' WHEN 'rounding_error' THEN 'Adjustment' ELSE 'Usage' END AS category, \
         CAST(cost AS NUMERIC) + IFNULL((SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE IFNULL(type, '') NOT IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')), 0) AS cost, \
         (SELECT SUM(CAST(amount AS NUMERIC)) FROM UNNEST(credits) WHERE type IN ('PROMOTION', 'CREDIT_TYPE_UNSPECIFIED')) AS promotion, \
         CAST(usage.amount_in_pricing_units AS NUMERIC) AS quantity, usage.pricing_unit AS unit, currency AS billingCurrency, service.description AS serviceName, sku.id AS skuId, \
         sku.description AS chargeDescription, location.region AS regionId, COALESCE({resource}) AS resourceId, \
         (SELECT ANY_VALUE(value) FROM UNNEST(labels) WHERE key = {key:?}) AS owner, project.id AS subAccountId \
         FROM `{table}` WHERE project.id = {project:?} {arrived}AND usage_start_time >= TIMESTAMP(\"{start}\") AND usage_start_time < TIMESTAMP(\"{end}\")), \
         UNNEST([STRUCT(category AS category, cost AS cost, quantity AS quantity, unit AS unit), STRUCT('Credit', promotion, CAST(NULL AS NUMERIC), CAST(NULL AS STRING))]) AS share \
         WHERE share.cost IS NOT NULL GROUP BY ALL) AS charge",
        key = Owner::KEY,
        project = project.id,
        start = period.start,
        end = period.end,
    ))
}
