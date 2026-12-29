use bollard_buildkit_proto::google::rpc;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, ReturnRequest, SolveRequest, llb_bridge_client::LlbBridgeClient, result};
use bollard_buildkit_proto::pb::Definition;
use tonic::metadata::errors::InvalidMetadataValue;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::{Request, Status, transport::Channel};

use super::frontend::Frontend;
use super::{Files, llb};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Gateway {
    client: LlbBridgeClient<Channel>,
    build: MetadataValue<Ascii>,
}

impl Gateway {
    pub(super) fn new(channel: Channel, build: &str) -> Result<Self, InvalidMetadataValue> {
        const DEFINITION_LIMIT: usize = 16 * 1024 * 1024;
        Ok(Self { client: LlbBridgeClient::new(channel).max_decoding_message_size(DEFINITION_LIMIT), build: build.parse()? })
    }

    pub(super) async fn evaluate(mut self, frontend: &Frontend, files: Files<'_>) -> Result<(), Status> {
        let answer = match self.result(frontend, files).await {
            Ok(result) => ReturnRequest { result: Some(result), error: None },
            Err(status) => ReturnRequest { result: None, error: Some(rpc::Status { code: status.code().into(), message: status.message().to_owned(), details: Vec::new() }) },
        };
        let request = self.request(answer);
        self.client.r#return(request).await.map(drop)
    }

    async fn result(&mut self, frontend: &Frontend, files: Files<'_>) -> Result<frontend::Result, Status> {
        match files {
            Files::Stage => self.solve(frontend.request(None)).await,
            Files::Difference { from, to } => {
                let (from, to) = (self.stage(frontend, from).await?, self.stage(frontend, to).await?);
                let definition = llb::difference(from, to).map_err(|source| Status::internal(source.to_string()))?;
                self.solve(SolveRequest { definition: Some(definition), ..SolveRequest::default() }).await
            }
        }
    }

    async fn stage(&mut self, frontend: &Frontend, stage: &str) -> Result<Definition, Status> {
        match self.solve(frontend.request(Some(stage))).await?.result {
            Some(result::Result::Ref(reference)) => Ok(reference.def.unwrap_or_default()),
            _ => Err(Status::failed_precondition(format!("stage `{stage}` has a result for more than one platform"))),
        }
    }

    async fn solve(&mut self, request: SolveRequest) -> Result<frontend::Result, Status> {
        let request = self.request(SolveRequest { allow_result_return: true, allow_result_array_ref: true, ..request });
        self.client.solve(request).await?.into_inner().result.ok_or_else(|| Status::internal("BuildKit solved a stage without a result"))
    }

    fn request<T>(&self, message: T) -> Request<T> {
        let mut request = Request::new(message);
        request.metadata_mut().insert("buildkit-controlapi-buildid", self.build.clone());
        request
    }
}
