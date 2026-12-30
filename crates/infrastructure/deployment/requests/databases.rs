use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, LOCAL};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::continuity::failover;
use crate::definition::target::{self, Target};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::postgres::indexes;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct ShowServers {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The PostgreSQL instance, such as main")]
    pub instance: Name,
}

impl Operation for ShowServers {
    type Answer<'answer> = Single<ClusterStatus>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, instance } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host);
            reply.send(&run.bounded(async || ClusterStatus::read(&operator, &instance).await).await?)
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct PromoteStandby {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The PostgreSQL instance, such as main")]
    pub instance: Name,
    #[arg(long, help = "The machine that is to write, such as machine:web2. Only for a writer that still answers. Otherwise the standby with the most of its log takes over")]
    pub to: Option<Id<{ Kind::Machine }>>,
    #[arg(long, value_name = "SIZE", help = "Accept that a lost writer takes up to this much of its log with it, such as `16 MB`. Defaults to the `failover` of the instance")]
    pub max_lag: Option<Size>,
    #[arg(long, help = "Fence the former writer and promote the standby")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for PromoteStandby {
    type Answer<'answer> = Single<Switchover>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, instance, to, max_lag, apply } = self;
        let max_lag = max_lag.map(|size| size.0.get());
        declared(lifetime, host, Some(&environment), async |run, document| {
            let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host).access(run).await?;
            let failure = if apply { Box::pin(failover::promote(run, &operator, &instance, to.clone(), max_lag)).await.err() } else { None };
            let read = run.bounded(async || Switchover::read(&operator, &instance, (to.as_ref(), max_lag, apply)).await).await?;
            reply.send_partial(read, |_| failure)
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Reindex {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    pub database: Option<Database>,
}

impl Operation for Reindex {
    type Answer<'answer> = Single<Rebuilt>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, database } = self;
        declared(lifetime, host, environment.name(), async |run, document| {
            let rebuilt = Box::pin(indexes::rebuild(run, document, &environment, host, database.as_ref())).await?;
            reply.send_partial(rebuilt, |rebuilt| rebuilt.failures)
        })
        .await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    database status: Read ShowServers, "Show which server of a PostgreSQL instance writes, how far each standby is, and what past failovers lost";
    database promote: Change PromoteStandby, "Show which standby can take over, or fence the writer and promote that standby";
    reindex: Change Reindex, "Rebuild the PostgreSQL indexes built before an update of their extension, beside reads and writes";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::continuity::failover::reports::{ClusterStatus, Diverged, MemberStatus, OpenFailover, Switchover};
pub use crate::services::postgres::indexes::Rebuilt;
