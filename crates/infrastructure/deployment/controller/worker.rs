use std::path::Path;

use zirbana::decoding::read;

use crate::DeploymentError;
use crate::application::workloads::{Command, Local};
use crate::continuity::ArchiveAccess;
use crate::continuity::schedule::Scheduled;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::machines::supervisor;
use crate::observation::monitoring::Monitor;
use crate::services::members::Attendance;
use crate::services::poolers::Routing;
use crate::services::postgres::queues::relays::Relay;
use crate::state::work::duties::StoreRetention;

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! perform {
    ($name:ident($settings:expr, $run:expr, $output:expr) { $($duty:ty),+ $(,)? }) => {
        match $name {
            $(<$duty as Duty>::NAME => Box::pin(read::<$duty>($settings)?.perform($run, $output)).await,)+
            _ => Err(DeploymentError::refused($name, "is no duty of the engine")),
        }
    };
}

pub async fn maintain(run: &Run, duty: &str, settings: &Path, output: &mut Output<'_>) -> Result<(), DeploymentError> {
    let settings = fs_err::tokio::read(settings).await?;
    perform!(duty(&settings, run, output) { Attendance, Command, Local, Monitor, Relay, Routing, Scheduled, StoreRetention<ArchiveAccess>, supervisor::Settings })
}
