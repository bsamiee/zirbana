use core::ops::RangeInclusive;
use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana_accounts::Identity;

use crate::access::{Connection, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Opening {
    pub(crate) protocol: Option<Protocol>,
    pub(crate) ports: RangeInclusive<u16>,
}

impl Opening {
    fn is_declared(&self, connections: &BTreeSet<Connection>, from: &Identity, to: &Identity) -> bool {
        let between = connections.iter().filter(|connection| connection.from == *from && connection.to == *to);
        between.filter(|connection| self.protocol == Some(connection.protocol)).any(|Connection { ports, .. }| ports.contains(self.ports.start()) && ports.contains(self.ports.end()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn exceed(openings: &[Opening], connections: &BTreeSet<Connection>, admits: impl Fn(&Identity, &Identity) -> bool) -> bool {
    let members = connections.iter().flat_map(|Connection { from, to, .. }| [from, to]).collect::<BTreeSet<_>>();
    let mut admitted = members.iter().copied().cartesian_product(members.iter().copied()).filter(|&(from, to)| from != to && admits(from, to));
    admitted.any(|(from, to)| openings.iter().any(|opening| !opening.is_declared(connections, from, to)))
}
