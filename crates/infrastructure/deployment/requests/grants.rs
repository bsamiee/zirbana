use zirbana::reference::{Address, EnvironmentAddress};

use super::{Partial, operations, request};
use crate::{DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

impl From<GrantList> for Partial<GrantList> {
    fn from(grants: GrantList) -> Self {
        let unresolved = (!grants.unread.is_empty()).then_some(DeploymentError::Unresolved("what other backends publish"));
        Self::new(grants, unresolved)
    }
}

#[request(environment, "The named environment that lends the object")]
pub struct Revoke {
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

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    grant list: Read List = Operator::list_grants => Partial<GrantList>, "List what the environment lends and borrows, who uses it, and what each import waits for";
    grant revoke: Change Revoke(object, consumer, apply, withdraw) = operator.revoke_grant(&object, &consumer, withdraw, apply) => Partial<RevocationReport>,
        "Show which programs lose their access to a lent object, or end it with its sessions at once";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::grants::access::{BorrowedObject, GrantList, LentObject, LoginStage, ProgramUse, Revocation, RevocationReport};
