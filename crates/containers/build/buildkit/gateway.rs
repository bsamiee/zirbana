use std::collections::BTreeMap;

use bollard_buildkit_proto::google::rpc;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::llb_bridge_client::LlbBridgeClient;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, ResolveSourceMetaRequest, ResolveSourceMetaResponse, ReturnRequest, SolveRequest};
use bollard_buildkit_proto::pb::{self, SourceOp};
use oci_spec::image::Platform;
use prost::Message;
use tonic::metadata::{Ascii, MetadataValue, errors::InvalidMetadataValue};
use tonic::{Request, Response, Status, transport::Channel};

use super::cache::Entry;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Gateway {
    pub(super) client: LlbBridgeClient<Channel>,
    pub(super) build: MetadataValue<Ascii>,
    pub(super) session: String,
    pub(super) native: Option<Platform>,
    pub(super) cache: Vec<Entry> = Vec::new(),
    pub(super) epoch: Option<&'static str> = None,
    pub(super) syntaxes: BTreeMap<String, String> = BTreeMap::new(),
}

impl Gateway {
    pub(super) fn new(channel: Channel, build: &str, session: String, native: Option<Platform>) -> Result<Self, InvalidMetadataValue> {
        const DEFINITION_LIMIT: usize = 16 * 1024 * 1024;
        Ok(Self { client: LlbBridgeClient::new(channel).max_decoding_message_size(DEFINITION_LIMIT), build: build.parse()?, session, native, .. })
    }

    pub(super) async fn solve(&self, request: SolveRequest) -> Result<frontend::Result, Status> {
        let request = self.request(SolveRequest { allow_result_return: true, allow_result_array_ref: true, ..request });
        self.client.clone().solve(request).await?.into_inner().result.ok_or_else(|| Status::internal("BuildKit solved a stage without a result"))
    }

    pub(super) async fn resolve(&self, source: SourceOp, platform: Option<pb::Platform>) -> Result<ResolveSourceMetaResponse, Status> {
        let request = self.request(ResolveSourceMetaRequest { source: Some(source), platform, ..ResolveSourceMetaRequest::default() });
        self.client.clone().resolve_source_meta(request).await.map(Response::into_inner)
    }

    pub(super) async fn finish(&self, outcome: Result<frontend::Result, Status>) -> Result<(), Status> {
        let answer = match outcome {
            Ok(result) => ReturnRequest { result: Some(result), error: None },
            Err(status) => {
                let details = rpc::Status::decode(status.details()).unwrap_or_default().details;
                ReturnRequest { result: None, error: Some(rpc::Status { code: status.code().into(), message: status.message().to_owned(), details }) }
            }
        };
        self.client.clone().r#return(self.request(answer)).await.map(drop)
    }

    fn request<T>(&self, message: T) -> Request<T> {
        let mut request = Request::new(message);
        request.metadata_mut().insert("buildkit-controlapi-buildid", self.build.clone());
        request
    }
}
