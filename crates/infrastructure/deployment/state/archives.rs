use core::cmp::Reverse;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::backups::Backups;
use zirbana::environment::Environment;
use zirbana::reference::Address;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::partitions::Located;
use super::work::Rewrite;
use super::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormerStore {
    pub policy: Backups,
    #[schemars(with = "String")]
    pub left: Timestamp,
}

impl Located<FormerStore> for Fingerprint {
    fn address(&self, _: &FormerStore) -> Address { environment_address() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn leaving(&self, named: &Environment) -> Option<&Backups> { self.declared.as_ref()?.backup.as_ref().filter(|applied| !is_declared(named, applied)) }

    pub(crate) fn former_policies(&self, named: &Environment) -> Vec<&Backups> {
        let recorded = self.former_stores.values().sorted_by_key(|former| Reverse(former.left)).map(|former| &former.policy).filter(|policy| !is_declared(named, policy));
        self.leaving(named).into_iter().chain(recorded).collect()
    }

    pub(crate) fn leave_store(&mut self, named: &Environment) -> Result<(), StateFailure> {
        let left = self.leaving(named).cloned();
        self.former_stores.retain(|_, former| !is_declared(named, &former.policy) && left.as_ref().is_none_or(|left| !left.store.shares_bucket(&former.policy.store)));
        let left = left.map(|policy| Ok::<_, StateFailure>((Fingerprint::of(&policy.store)?, FormerStore { policy, left: Timestamp::now() })));
        self.former_stores.extend(left.transpose()?);
        Ok(())
    }
}

fn is_declared(named: &Environment, policy: &Backups) -> bool { named.backup.as_ref().is_some_and(|declared| declared.store.shares_bucket(&policy.store)) }
