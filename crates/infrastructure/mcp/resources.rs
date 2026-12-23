use core::future::ready;
use std::error::Report;

use itertools::Itertools;
use rmcp::ErrorData;
use rmcp::handler::server::common::reject_cursor;
use rmcp::model::{
    CompleteRequestParams, CompleteResult, CompletionInfo, ListResourceTemplatesResult, ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
    ReadResourceResult, Reference, Resource, ResourceContents, ResourceTemplate,
};
use rmcp::service::{RequestContext, RoleServer};
use strum::VariantArray;
use tokio_util::sync::CancellationToken;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::plan::Target;
use zirbana_deployment::requests::{BackupList, History, Inspect, Metrics, Plan, Request, defined};

use crate::server::{Server, internal};
use crate::tools::{Scope, Values};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

const NAMESPACE: &str = "zirbana://";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, strum::Display, strum::EnumString, strum::VariantArray)]
#[strum(serialize_all = "kebab-case")]
enum EnvironmentResource {
    State,
    Plan,
    Metrics,
    Backups,
}

impl EnvironmentResource {
    fn template(self) -> String { format!("{NAMESPACE}{self}/{{environment}}") }

    const fn is_local(self) -> bool { matches!(self, Self::Plan | Self::Metrics) }

    fn of(uri: &str) -> Option<(Self, &str)> {
        let (subject, name) = uri.strip_prefix(NAMESPACE)?.split_once('/')?;
        Some((subject.parse().ok()?, name))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub(crate) fn resources(request: Option<&PaginatedRequestParams>) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> + use<> {
        ready(reject_cursor(request).map(|()| {
            ListResourcesResult::with_all_items(vec![Resource::new(SCHEMA, "schema").with_mime_type("application/schema+json"), Resource::new(DOCUMENT, "document").with_mime_type("application/json")])
        }))
    }

    pub(crate) fn resource_templates(request: Option<&PaginatedRequestParams>) -> impl Future<Output = Result<ListResourceTemplatesResult, ErrorData>> + use<> {
        ready(reject_cursor(request).map(|()| {
            let templates = EnvironmentResource::VARIANTS.iter().map(|kind| ResourceTemplate::new(kind.template(), kind.to_string()).with_mime_type("application/json"));
            ListResourceTemplatesResult::with_all_items(templates.collect())
        }))
    }

    pub(crate) async fn complete_environment(&self, request: CompleteRequestParams, context: RequestContext<RoleServer>) -> Result<CompleteResult, ErrorData> {
        let kind = match &request.r#ref {
            Reference::Resource(resource) if request.argument.name == "environment" => EnvironmentResource::of(&resource.uri).filter(|(_, name)| *name == "{environment}").map(|(kind, _)| kind),
            _ => None,
        };
        let Some(kind) = kind else { return Ok(CompleteResult::default()) };
        let read = self.run("complete environment", Scope::default(), context.ct, async |run, host| {
            defined(run, host, async |_, definition| {
                let named = definition.document().environments.iter().map(|environment| environment.id.name().as_ref()).chain(kind.is_local().then_some(LOCAL));
                Ok(named.filter(|name| name.starts_with(&request.argument.value)).sorted_unstable().dedup().map(str::to_owned).collect::<Vec<_>>())
            })
            .await
        });
        let names = read.await.map_err(failed)?;
        let total = names.len();
        let suggestions = names.into_iter().take(CompletionInfo::MAX_VALUES).collect();
        Ok(CompleteResult::new(CompletionInfo::with_pagination(suggestions, u32::try_from(total).ok(), total > CompletionInfo::MAX_VALUES).map_err(internal)?))
    }

    pub(crate) async fn resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri;
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (serde_json::to_string(&Document::schema()).map_err(internal)?, "application/schema+json"),
            DOCUMENT => {
                let read = self.run("read document", Scope::default(), context.ct, async |run, host| defined(run, host, async |_, definition| Ok(definition.bytes().to_vec())).await);
                (String::from_utf8(read.await.map_err(failed)?).map_err(internal)?, "application/json")
            }
            address if let Some((kind, selector)) = EnvironmentResource::of(address) => {
                let named = || selector.parse::<Name>().map_err(invalid);
                let target = || selector.parse::<Target>().map_err(invalid);
                let text = match kind {
                    EnvironmentResource::Plan => self.read(Plan { environment: target()? }, context.ct).await,
                    EnvironmentResource::Metrics => self.read(Metrics { environment: target()?, otlp: false, retain: false, history: History::default() }, context.ct).await,
                    EnvironmentResource::State => self.read(Inspect { environment: named()? }, context.ct).await,
                    EnvironmentResource::Backups => self.read(BackupList { environment: named()?, database: None }, context.ct).await,
                };
                (text?, "application/json")
            }
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }

    async fn read<R: Request>(&self, request: R, token: CancellationToken) -> Result<String, ErrorData> {
        let mut values = Values::default();
        let read = self.run(R::NAME, Scope::default(), token, async |run, host| request.answer(run, host, &mut values).await).await;
        match (values.into_value(R::REPEATS), read) {
            (Some(value), _) => Ok(value.to_string()),
            (None, read) => Err(read.err().map_or_else(|| internal("the request gave no answer"), failed)),
        }
    }
}

// --- [ERRORS]

fn invalid(error: impl core::fmt::Display) -> ErrorData { ErrorData::invalid_params(error.to_string(), None) }

fn failed(error: DeploymentError) -> ErrorData { internal(Report::new(error)) }
