use std::path::Path;

use zirbana::decoding::read;

use crate::DeploymentError;
use crate::application::workloads::{Command, Local};
use crate::continuity::ArchiveAccess;
use crate::continuity::schedule::Scheduled;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::machines::supervisor;
use crate::observation::service;
use crate::services::members::Attendance;
use crate::services::postgres::queues::relays::Relay;
use crate::services::routers::Routing;
use crate::state::work::duties::StoreRetention;

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! perform {
    ($name:ident($settings:expr, $run:expr, $output:expr) { $($duty:ty),+ $(,)? }) => {
        match $name {
            $(<$duty as Duty>::NAME => Box::pin(read::<$duty>($settings)?.perform($run, $output)).await,)+
            _ => Err(DeploymentError::Destination { name: $name.to_owned(), reason: "is no duty of the engine".to_owned() }),
        }
    };
}

pub async fn maintain(run: &Run, duty: &str, settings: &Path, output: &mut Output<'_>) -> Result<(), DeploymentError> {
    let settings = fs_err::tokio::read(settings).await?;
    perform!(duty(&settings, run, output) { Attendance, Command, Local, Relay, Routing, Scheduled, StoreRetention<ArchiveAccess>, service::Settings, supervisor::Settings })
}
