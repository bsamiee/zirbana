use core::future::ready;
use core::pin::pin;
use core::time::Duration;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{SolveRequest, SolveResponse, StatusRequest};
use futures::{StreamExt, TryFutureExt};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tonic::{Response, Status, transport::Channel};

use super::progress::Progress;
use super::session::Session;
use crate::errors::BuildError;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INACTIVITY: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Solve<Serving = Session> {
    pub(super) request: SolveRequest,
    pub(super) session: Serving,
    pub(super) progress: Progress,
}

impl Solve {
    pub(super) async fn open(self, channel: Channel) -> Solve<Result<impl Future<Output = Status>, Status>> {
        let Self { request, session, progress } = self;
        let session = session.serve(&request.session, ControlClient::new(channel)).await;
        Solve { request, session, progress }
    }
}

impl<Serving: Future<Output = Status>> Solve<Result<Serving, Status>> {
    pub(super) async fn run(self, channel: Channel, cancellation: CancellationToken) -> Result<SolveResponse, BuildError> {
        let Self { request, session, mut progress } = self;
        let [mut control, mut watching] = [channel.clone(), channel].map(ControlClient::new);
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let mut reports = pin!(watching.status(status).map_ok(Response::into_inner).try_flatten_stream().scan((), |(), report| ready(report.ok())).fuse());
        let answer = {
            let mut solving = pin!(async {
                let serving = session?;
                let mut solving = pin!(control.solve(request));
                let answer = tokio::select! {
                    biased;
                    answer = &mut solving => answer,
                    ended = serving => timeout(INACTIVITY, solving).await.unwrap_or(Err(ended)),
                };
                answer.map(Response::into_inner)
            });
            loop {
                tokio::select! {
                    biased;
                    () = cancellation.cancelled() => break Err(Status::cancelled("nobody waits for this build any more")),
                    answer = &mut solving => break answer,
                    Some(report) = reports.next() => progress.record(report),
                }
            }
        };
        while let Ok(Some(report)) = timeout(INACTIVITY, reports.next()).await {
            progress.record(report);
        }
        progress.finish(answer)
    }
}
