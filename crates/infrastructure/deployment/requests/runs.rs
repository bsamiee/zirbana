use uuid::Uuid;

use super::{operations, request};
use crate::releases::runs::{Action, RunReport};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(subject, target)]
pub struct RunRequest<const ACTION: Action> {
    #[arg(help = "The run identity")]
    pub id: Uuid,
    #[arg(long, help = "Include changes after this event number. Follow starts at the beginning by default")]
    pub after: Option<u64>,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    run follow: Read RunRequest<{ Action::Follow }>(id, after) = context.control_run(id, Action::Follow, after) => RunReport, "Follow a retained operation from its saved position";
    run resume: Run RunRequest<{ Action::Resume }>(id, after) = context.control_run(id, Action::Resume, after) => RunReport, "Continue an interrupted operation";
    run cancel: Change RunRequest<{ Action::Cancel }>(id, after) = context.control_run(id, Action::Cancel, after) => RunReport, "Ask a worker to stop and report its current state";
}
