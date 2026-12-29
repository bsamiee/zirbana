use core::future::pending;
use core::num::NonZero;

use zirbana::daemon::{Daemon, OUTBOX_RELAY, Supervision};
use zirbana_placement::PlanError;
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::DeploymentError;
use crate::continuity::Backups;
use crate::continuity::pruning::Pruned;
use crate::continuity::schedule;
use crate::host::Run;
use crate::host::duty::Duty;
use crate::network::ingress::liveness;
use crate::observation::{collection, monitoring};
use crate::requests::Reply;
use crate::requests::backups::{BackupCreate, BackupPrune};
use crate::services::postgres::queues::relays::{self, Relays};
use crate::state::record::Record;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Relays {
    pub(crate) fn daemon(&self, record: &Record, version: &str) -> Result<Option<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, DeploymentError> {
        let logins = Some(self.logins(record)?).filter(|logins| !logins.is_empty());
        let relaying = logins.map(|logins| Duty::Relay(logins).daemon(OUTBOX_RELAY, version)).transpose()?;
        let quiet = ("ZIRBANA_LOG".parse().map_err(PlanError::from)?, "warn".to_owned().into());
        Ok(relaying.map(|daemon| Daemon { env: daemon.env.into_iter().chain([quiet]).collect(), ..daemon }))
    }
}

pub async fn maintain(run: &Run, encoded: &str, reply: &mut (impl Reply<BackupCreate> + Reply<BackupPrune>)) -> Result<(), DeploymentError> {
    match Duty::read(encoded)? {
        Duty::Workloads(driver) => Box::pin(driver.run(run)).await,
        Duty::Command(command) => Box::pin(command.run()).await,
        Duty::Monitor(settings) => Box::pin(monitoring::run(run, &settings.path)).await,
        Duty::Collect(settings) => Box::pin(collection::run(run, &settings.path)).await,
        Duty::Liveness(project) => Box::pin(liveness::watch(run, project)).await,
        Duty::Relay(logins) => {
            let relays = relays::start(&logins)?;
            let result = run.held(async || pending().await).await;
            relays::finish(relays, result).await
        }
        Duty::Archive(scheduled) => {
            let environment = scheduled.environment.clone();
            let reply: &mut dyn Reply<BackupCreate> = reply;
            let answered = schedule::run(run, scheduled).await.and_then(|backups| reply.send_partial(backups, Backups::failures));
            answered.map_err(|error| error.within(Some(environment)))
        }
        Duty::Prune(retention) => {
            let environment = retention.environment.clone();
            let reply: &mut dyn Reply<BackupPrune> = reply;
            let answered = schedule::prune(run, retention).await.and_then(|pruned| reply.send_partial(pruned, Pruned::failures));
            answered.map_err(|error| error.within(Some(environment)))
        }
    }
}
