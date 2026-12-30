use core::{cmp::Ordering, iter};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Deserialize;

use super::{Member, MemberName, Role, Standby};
use crate::statistics::Sample;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitChange {
    Restart { member: MemberName, limits: BTreeMap<String, u64> },
    Wait { member: MemberName },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct DefaultLimits(pub BTreeMap<String, u64>);

impl Sample for DefaultLimits {
    const QUERY: &'static str = "SELECT jsonb_object_agg(name, boot_val::bigint) FROM pg_catalog.pg_settings
        WHERE name IN ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes')";
}

impl LimitChange {
    #[must_use]
    pub fn next<E>(desired: &BTreeMap<String, u64>, answers: &BTreeMap<MemberName, Result<Member, E>>) -> Option<Self> {
        let members = answers.iter().filter_map(|(name, answer)| Some((name, answer.as_ref().ok()?)));
        let (name, writer) = members.clone().filter(|(_, member)| member.is_writer()).max_by_key(|(_, member)| member.position.timeline)?;
        let standbys = members.filter_map(|(name, member)| match &member.role {
            Role::Standby(Standby { replayed, .. }) => Some((name, &member.limits, *replayed)),
            Role::Writer { .. } => None,
        });
        let restart = |member: &MemberName, limits| Self::Restart { member: member.clone(), limits };
        let wait = |member: &MemberName| Self::Wait { member: member.clone() };
        let differs = |limits: &BTreeMap<String, u64>| desired.iter().any(|(limit, value)| limits.get(limit) != Some(value));
        let required = highest(desired, &writer.limits);
        let raising = standbys.clone().find_map(|(name, limits, _)| {
            let raised = highest(&required, limits);
            (raised != *limits).then(|| restart(name, raised))
        });
        let silent = || answers.iter().find(|(_, answer)| answer.is_err()).map(|(name, _)| wait(name));
        let writing = || differs(&writer.limits).then(|| silent().unwrap_or_else(|| restart(name, desired.clone())));
        let lowering = || {
            let (name, _, replayed) = standbys.clone().find(|(_, limits, _)| differs(limits))?;
            Some(match replayed.cmp(&writer.position.lsn) {
                Ordering::Less => wait(name),
                Ordering::Equal | Ordering::Greater => restart(name, desired.clone()),
            })
        };
        raising.or_else(writing).or_else(lowering)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn highest(one: &BTreeMap<String, u64>, other: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    iter::chain(one, other).map(|(limit, &value)| (limit.clone(), value)).into_grouping_map().max().into_iter().collect()
}
