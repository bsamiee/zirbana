use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::llb_bridge_client::LlbBridgeClient;
use bollard_buildkit_proto::moby::buildkit::v1::{SolveRequest, SolveResponse, StatusRequest, frontend};
use futures::future::{Either, select};
use futures::{StreamExt, TryFutureExt};
use hyper::HeaderMap;
use hyper::header::{HeaderName, HeaderValue};
use oci_spec::distribution::Reference;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tonic::{Response, Status, metadata::MetadataMap};
use tracing::Instrument;
use uuid::Uuid;

use super::gateway::Gateway;
use super::progress::{Progress, reason};
use super::session::{Archive, Session};
use super::{Build, Builder, Request, repository};
use crate::errors::BuildError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Builder {
    pub(super) async fn solve<T>(
        &self,
        Request { capture, build: Build { registry, observer, .. }, folders, secrets }: &Request<'_>,
        control: SolveRequest,
        image: Option<&Reference>,
        archive: Option<Archive>,
        evaluation: impl AsyncFnOnce(Gateway) -> Result<(frontend::Result, T), Status>,
    ) -> Result<(SolveResponse, T), BuildError> {
        const INACTIVITY: Duration = Duration::from_secs(5);
        const DEFINITION_LIMIT: usize = 16 * 1024 * 1024;
        let lost = |status: Status| BuildError::Connection { reason: reason(&status).into() };
        let slot = Arc::clone(&self.slots).acquire_owned().await.map_err(io::Error::other)?;
        let [build, session_id] = [(); 2].map(|()| Uuid::new_v4().simple().to_string());
        let session =
            Session { credentials: registry.credentials(), folders: Arc::clone(folders), secrets: secrets.clone(), shared_key: image.map_or_default(repository), archive: Mutex::new(archive) };
        let serving = session.serve(&session_id, ControlClient::new(self.channel.clone())).await.map_err(lost)?;
        let client = LlbBridgeClient::new(self.channel.clone()).max_decoding_message_size(DEFINITION_LIMIT);
        let metadata = MetadataMap::from_headers(HeaderMap::from_iter([(HeaderName::from_static("buildkit-controlapi-buildid"), build.parse::<HeaderValue>().map_err(io::Error::other)?)]));
        let gateway = Gateway { client, metadata, session: session_id.clone(), native: self.offer.native.clone(), .. };
        let mut progress = Progress::new(&image.map_or_else(|| capture.digest().to_string(), Reference::whole), observer.clone(), secrets.mask());

        let cancellation = CancellationToken::new();
        let _caller = cancellation.clone().drop_guard();
        let [mut solver, mut watcher] = [(); 2].map(|()| ControlClient::new(self.channel.clone()));
        let solving = async move {
            let _slot = slot;
            let status = StatusRequest { r#ref: build.clone() };
            let mut reports = pin!(watcher.status(status).map_ok(Response::into_inner).try_flatten_stream().scan((), |(), report| ready(report.ok())).fuse());
            let mut serving = pin!(serving);
            let answer = {
                let mut solving = pin!(solver.solve(SolveRequest { r#ref: build, session: session_id, ..control }).map_ok(Response::into_inner));
                loop {
                    tokio::select! {
                        biased;
                        () = cancellation.cancelled() => break Err(Status::cancelled("nobody waits for this build any more")),
                        answer = &mut solving => break answer,
                        ended = &mut serving => break timeout(INACTIVITY, &mut solving).await.unwrap_or(Err(ended)),
                        Some(report) = reports.next() => progress.record(report),
                    }
                }
            };
            while let Ok(Some(report)) = timeout(INACTIVITY, reports.next()).await {
                progress.record(report);
            }
            progress.finish(answer)
        };
        let solving = tokio::spawn(Box::pin(solving.in_current_span()));
        let running = async { solving.await.map_err(io::Error::from)? };
        let evaluating = async {
            let (answer, value) = evaluation(gateway.clone()).await.map_or_else(|status| (Err(status.clone()), Err(status)), |(answer, value)| (Ok(answer), Ok(value)));
            gateway.finish(answer).await.and(value)
        };
        let outcome = match select(pin!(running), pin!(evaluating)).await {
            Either::Left((Ok(answer), evaluating)) => evaluating.await.map(|value| (answer, value)).map_err(lost),
            Either::Left((Err(failure), _)) => Err(failure),
            Either::Right((Ok(value), running)) => running.await.map(|answer| (answer, value)),
            Either::Right((Err(status), running)) => Err(timeout(INACTIVITY, running).await.ok().and_then(Result::err).unwrap_or_else(|| lost(status))),
        };
        let unread = if let Err(BuildError::Solve { image: Some(image), .. }) = &outcome { registry.resolve(image).await.err() } else { None };
        match unread.filter(|refused| matches!(refused.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::ResourceBusy)) {
            Some(refused) => Err(refused.into()),
            None => outcome,
        }
    }
}
