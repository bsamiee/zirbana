use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::grants::access;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct List {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Operation for List {
    type Answer<'answer> = Single<GrantList>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let listed = Box::pin(access::list(run, document, host, &environment)).await?;
            reply.send_partial(listed, |listed| (!listed.unread.is_empty()).then_some(DeploymentError::Unresolved("what other backends publish")))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Revoke {
    #[arg(help = "The named environment that lends the object")]
    pub environment: Name,
    #[arg(help = "The object as `grant list` names it, such as app:api/database:db")]
    pub object: Address,
    #[arg(help = "The environment that loses its access, such as shop/production")]
    pub consumer: EnvironmentAddress,
    #[arg(long, help = "End the access. Without it, the answer names the programs that would lose it")]
    #[serde(default)]
    pub apply: bool,
    #[arg(long, help = "Take a revocation back, so that the next apply issues a login again")]
    #[serde(default)]
    pub withdraw: bool,
}

impl Operation for Revoke {
    type Answer<'answer> = Single<RevocationReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, object, consumer, apply, withdraw } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let (report, failures) = Box::pin(access::revoke(run, document, host, &environment, Requested { object, consumer, withdraw }, apply)).await?;
            reply.send_partial(report, |_| failures)
        })
        .await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    grant list: Read List, "List what the environment lends and borrows, who uses it, and what each import waits for";
    grant revoke: Change Revoke, "Show which programs lose their access to a lent object, or end it with its sessions at once";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::grants::access::{BorrowedObject, GrantList, LentObject, LoginStage, ProgramUse, Requested, Revocation, RevocationReport};
