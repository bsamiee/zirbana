use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, Kind};

use crate::PlanError;
use crate::dependencies::{Dependencies, Link, LinkIndex, Relation, reachable};
use crate::errors::{PlacementConflict, require_empty};
use crate::scheduling::Evidence;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Change {
    #[schemars(with = "Option<BTreeSet<Address>>", length(min = 1))]
    pub chosen: Option<NEBTreeSet<Address>> = None,
    pub removed: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Role {
    Included,
    Required,
    Affected,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Reason {
    Chosen,
    Absent,
    Retained,
    #[serde(untagged)]
    #[display("{_0}")]
    Link(Link),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Member {
    pub role: Role,
    pub because: BTreeSet<Reason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Selection(pub BTreeMap<Address, Member>);

impl Selection {
    #[must_use]
    pub fn role(&self, address: &Address) -> Option<Role> { self.0.get(address).map(|member| member.role) }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn affected(&self) -> impl Iterator<Item = (&Address, &BTreeSet<Reason>)> {
        self.0.iter().filter(|(_, member)| member.role == Role::Affected).map(|(address, member)| (address, &member.because))
    }
}

impl fmt::Display for Selection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(address, Member { role, because })| writeln!(out, "{role} {address}: {}", because.iter().format(", "))) }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Extent {
    Affected,
    Needed,
    Owned,
    Included,
}

struct Graph<'link> {
    outgoing: LinkIndex<'link>,
    incoming: LinkIndex<'link>,
    present: BTreeSet<&'link Address>,
    stays: BTreeSet<&'link Address>,
    removed: bool,
}

impl<'link> Graph<'link> {
    fn joins(&self, reached: &BTreeSet<(&'link Address, Extent)>, link: &'link Link, extent: Extent) -> bool {
        let is_held = |holder: &'link Link| reached.contains(&(&holder.from, extent));
        let is_whole = || self.incoming.of(&link.to).filter(|holder| holder.holds()).all(is_held);
        let is_configured = link.relation == Relation::Configures && !self.removed && is_held(link);
        link.holds() && !(extent == Extent::Included && self.stays.contains(&link.to)) && (is_configured || is_whole())
    }

    fn needs(&self, address: &'link Address) -> (&'link Address, Extent) {
        let unit = self.incoming.of(address).find(|link| link.relation == Relation::Runs).map_or(address, |link| &link.from);
        let is_absent = !self.removed && ![address, unit].iter().any(|held| self.present.contains(held));
        if is_absent { (unit, Extent::Included) } else { (address, Extent::Needed) }
    }

    fn follow(&self, reached: &BTreeSet<(&'link Address, Extent)>, (address, extent): (&'link Address, Extent)) -> Vec<(&'link Address, Extent)> {
        let (links, users) = (self.outgoing.of(address), self.incoming.of(address));
        match extent {
            Extent::Included | Extent::Owned => {
                let apps = users.filter(|link| link.relation == Relation::Runs && !self.removed).map(|link| self.needs(&link.from));
                let joined = links.filter(|link| self.joins(reached, link, extent)).map(|link| (&link.to, extent));
                let shares = self.outgoing.of(address).filter(|link| extent == Extent::Included && link.relation == Relation::Needs && address.kind() != Kind::App);
                let lesser = [Extent::Owned, Extent::Needed, Extent::Affected].map(|lesser| (address, lesser));
                apps.chain(joined).chain(shares.map(|link| (&link.to, Extent::Affected))).chain(lesser).collect()
            }
            Extent::Needed => links.filter(|link| link.requires() && !(self.removed && link.relation == Relation::Uses)).map(|link| self.needs(&link.to)).collect(),
            Extent::Affected => users.filter(|link| link.consumes() && self.present.contains(&link.from)).map(|link| (&link.from, Extent::Affected)).collect(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Dependencies {
    pub fn select(&self, change: &Change, evidence: &Evidence) -> Result<Selection, PlanError> {
        let (declared, named) = (self.declared().collect::<BTreeSet<_>>(), self.units(change));
        require_empty(named.iter().filter(|address| !declared.contains(address)).cloned().map(PlacementConflict::Unknown)).map_err(PlanError::Conflicts)?;

        let (outgoing, incoming) = (self.indexed(|link| &link.from), self.indexed(|link| &link.to));
        let is_released = |address: &Address| outgoing.of(address).any(|link| link.relation == Relation::Needs && link.to.kind() != Kind::Instance && named.contains(&link.to));
        let stays = self.roots.iter().chain(self.retained.iter().filter(|address| !is_released(address))).filter(|_| change.removed).collect();
        let graph = Graph { outgoing, incoming, present: self.present(evidence), stays, removed: change.removed };
        let everything = self.roots.iter().filter(|_| change.chosen.is_none()).map(|root| (root, Extent::Owned));
        let reached = reachable(everything.chain(named.iter().map(|address| (address, Extent::Included))), |reached, fact| graph.follow(reached, fact));

        let stranded = self.links.iter().filter(|link| {
            let gone = match link.relation {
                Relation::Uses => Extent::Owned,
                Relation::Runs | Relation::Needs | Relation::Configures | Relation::RunsOn => Extent::Included,
            };
            change.removed && link.requires() && reached.contains(&(&link.to, gone)) && !reached.contains(&(&link.from, gone))
        });
        require_empty(stranded.cloned().map(PlacementConflict::Stranded)).map_err(PlanError::Conflicts)?;

        let furthest = reached.iter().copied().filter(|&(address, extent)| extent != Extent::Needed || address.kind() != Kind::App).collect::<BTreeMap<_, _>>();
        let members = furthest.into_iter().map(|(address, extent)| {
            let runs = graph.outgoing.of(address).filter(|link| link.relation == Relation::Runs).map(|link| &link.to);
            let needed = runs.chain([address]).flat_map(|held| graph.incoming.of(held)).filter(|link| link.from != *address && reached.contains(&(&link.from, Extent::Needed)));
            let used = graph.outgoing.of(address).filter(|link| link.consumes() && reached.contains(&(&link.to, Extent::Affected)));
            let is_joined = || graph.incoming.of(address).any(|link| graph.joins(&reached, link, extent));
            let (role, own, links) = match extent {
                Extent::Affected => (Role::Affected, None, used.collect_vec()),
                Extent::Needed => (Role::Required, None, needed.collect()),
                Extent::Owned => (Role::Required, Some(Reason::Retained), needed.collect()),
                Extent::Included if named.contains(address) => (Role::Included, Some(Reason::Chosen), needed.collect()),
                Extent::Included => (Role::Included, (!is_joined()).then_some(Reason::Absent), needed.collect()),
            };
            (address.clone(), Member { role, because: links.into_iter().cloned().map(Reason::Link).chain(own).collect() })
        });
        Ok(Selection(members.collect()))
    }
}
