use rmcp::model::{ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RequestContext, RoleServer};
use tokio_util::sync::CancellationToken;

use crate::tools::ToolOutcome;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn run(work: impl Future<Output = ToolOutcome>, stop: CancellationToken, context: RequestContext<RoleServer>, cancelled: impl Future<Output = ()>) -> ToolOutcome {
    let token = context.meta.get_progress_token();
    notify(&context.peer, token.clone(), 0.0, "Started").await;
    let mut operation = core::pin::pin!(work);
    let outcome = tokio::select! {
        outcome = &mut operation => outcome,
        () = cancelled => {
            stop.cancel();
            operation.await
        }
    };
    if !outcome.cancelled {
        notify(&context.peer, token, 1.0, "Finished").await;
    }
    outcome
}

async fn notify(peer: &Peer<RoleServer>, token: Option<ProgressToken>, progress: f64, message: &str) {
    if let Some(token) = token {
        drop(peer.notify_progress(ProgressNotificationParam::new(token, progress).with_total(1.0).with_message(message)).await);
    }
}
