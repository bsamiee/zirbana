use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};

use super::{At, Partial, Unary, operations, request};
use crate::DeploymentError;
use crate::releases::reviews::Rendered;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct ShowServers {
    #[arg(help = "The PostgreSQL instance, such as main")]
    pub instance: Name,
}

#[request(environment)]
pub struct PromoteStandby {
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

#[request(target)]
pub struct Reindex {
    #[arg(long, value_name = "INSTANCE/NAME", help = "Rebuild those of one database, such as main/shop_db")]
    pub database: Option<Database>,
}

impl Unary for Reindex {
    type Answer = Partial<Rendered<Rebuilt>>;

    async fn answer(self, context: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let rebuilt = Box::pin(context.rebuild_indexes(self.database.as_ref())).await?;
        Partial::failing(rebuilt, |rebuilt| rebuilt.failures)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    database status: Read ShowServers(instance) = operator.database_servers(&instance) => ClusterStatus,
        "Show which server of a PostgreSQL instance writes, how far each standby is, and what past failovers lost";
    database promote: Change PromoteStandby(instance, to, max_lag, apply) = operator.switch_over(&instance, to.as_ref(), max_lag.map(|size| size.0.get()), apply) => Partial<Switchover>,
        "Show which standby can take over, or fence the writer and promote that standby";
    reindex: Change Reindex, "Rebuild the PostgreSQL indexes built before an update of their extension, beside reads and writes";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::continuity::failover::reports::{ClusterStatus, Diverged, MemberStatus, OpenFailover, Switchover};
pub use crate::services::postgres::indexes::Rebuilt;
