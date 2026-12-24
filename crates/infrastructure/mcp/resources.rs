use core::future::ready;

use rmcp::ErrorData;
use rmcp::handler::server::common::reject_cursor;
use rmcp::model::{ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource, ResourceContents};
use rmcp::service::{RequestContext, RoleServer};
use zirbana::project::Document;
use zirbana_deployment::requests::defined;

use crate::server::{Session, internal};
use crate::tools::{Failure, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA: &str = "zirbana://schema";

const DOCUMENT: &str = "zirbana://document";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Session {
    pub(crate) fn resources(request: Option<&PaginatedRequestParams>) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> + use<> {
        ready(reject_cursor(request).map(|()| {
            ListResourcesResult::with_all_items(vec![Resource::new(SCHEMA, "schema").with_mime_type("application/schema+json"), Resource::new(DOCUMENT, "document").with_mime_type("application/json")])
        }))
    }

    pub(crate) async fn resource(&self, request: ReadResourceRequestParams, context: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri;
        let (text, mime_type) = match uri.as_str() {
            SCHEMA => (serde_json::to_string(&Document::schema()).map_err(internal)?, "application/schema+json"),
            DOCUMENT => {
                let read = self.run("read document", Scope::default(), context.ct, async |run, host| defined(run, host, async |_, definition| Ok(definition.bytes().to_vec())).await);
                (String::from_utf8(read.await.map_err(|error| Failure::new(&error, None).into_error_data())?).map_err(internal)?, "application/json")
            }
            _ => return Err(ErrorData::resource_not_found(uri, None)),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime_type)]).into())
    }
}
