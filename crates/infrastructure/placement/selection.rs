use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::Serialize;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Kind};

use crate::PlanError;
use crate::dependencies::{Dependencies, Link, Relation, reach};
use crate::errors::{PlacementConflict, none};
use crate::scheduling::Evidence;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub chosen: Option<NEBTreeSet<Address>> = None,
    pub removed: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Role {
    Included,
    Required,
    Affected,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub role: Role,
    pub because: BTreeSet<Reason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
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

struct Graph<'link> {
    outgoing: BTreeMap<&'link Address, Vec<&'link Link>>,
    incoming: BTreeMap<&'link Address, Vec<&'link Link>>,
    retained: &'link BTreeSet<Address>,
}

impl<'link> Graph<'link> {
    fn from(&self, address: &Address, relation: Relation) -> impl Iterator<Item = &'link Link> {
        self.outgoing.get(address).into_iter().flatten().copied().filter(move |link| link.relation == relation)
    }

    fn covered(&self, chosen: &BTreeSet<&'link Address>, retains: bool) -> BTreeSet<&'link Address> {
        let grown = iter::successors(Some(chosen.clone()), |held| {
            let stays = |address| retains && self.retained.contains(address) && !self.from(address, Relation::Needs).any(|link| link.to.kind() != Kind::Instance && held.contains(&link.to));
            let belongs = |links: &[&Link]| {
                let holders = |relations: &[Relation]| links.iter().filter(|link| relations.contains(&link.relation)).map(|link| held.contains(&link.from)).collect_vec();
                let owners = holders(&[Relation::Runs, Relation::Needs]);
                holders(&[Relation::Configures]).contains(&true) || !owners.is_empty() && !owners.contains(&false)
            };
            let joined = self.incoming.iter().filter(|(address, links)| !held.contains(*address) && !stays(address) && belongs(links)).map(|(address, _)| *address).collect_vec();
            (!joined.is_empty()).then(|| held.iter().copied().chain(joined).collect())
        });
        grown.last().unwrap_or_default()
    }

    fn needed(&self, included: &BTreeSet<&'link Address>, removed: bool) -> BTreeSet<&'link Address> {
        let apps = included.iter().filter(|_| !removed).filter_map(|address| self.incoming.get(address)).flatten().filter(|link| link.relation == Relation::Runs).map(|link| &link.from);
        reach(&self.outgoing, included.iter().copied().chain(apps), |link| {
            let follows = !(link.to.kind() == Kind::Route || link.relation == Relation::Runs || removed && link.relation == Relation::Uses);
            follows.then_some(&link.to)
        })
    }

    fn consumers(&self, included: &BTreeSet<&'link Address>, owned: &BTreeSet<&'link Address>, present: &BTreeSet<&Address>) -> BTreeSet<&'link Address> {
        let shared = included.iter().filter(|address| address.kind() != Kind::App).flat_map(|address| self.from(address, Relation::Needs)).map(|link| &link.to);
        reach(&self.incoming, owned.iter().copied().chain(shared), |link| (consumes(link) && present.contains(&link.from)).then_some(&link.from))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Dependencies {
    pub fn select(&self, change: &Change, evidence: &Evidence) -> Result<Selection, PlanError> {
        let index = |end: fn(&Link) -> &Address| grouped::<_, _, Vec<_>>(self.links.iter().map(|link| (end(link), [link])));
        let graph = Graph { outgoing: index(|link| &link.from), incoming: index(|link| &link.to), retained: &self.retained };
        let (known, present, named) = (self.addresses().collect::<BTreeSet<_>>(), self.present(evidence), self.units(change));
        let (mut chosen, unknown): (BTreeSet<_>, Vec<_>) = named.iter().map(|address| known.get(address).copied().ok_or_else(|| PlacementConflict::Unknown(address.clone()))).partition_result();
        none(unknown).map_err(PlanError::Conflicts)?;
        let app = |address: &Address| graph.incoming.get(address).into_iter().flatten().find(|link| link.relation == Relation::Runs).map(|link| &link.from);
        let (included, needed) = loop {
            let included = graph.covered(&chosen, change.removed);
            let needed = graph.needed(&included, change.removed);
            let absent = needed.difference(&included).copied().filter(|address| address.kind() != Kind::App && !change.removed && !present.contains(address));
            let joining = absent.map(|address| app(address).unwrap_or(address)).filter(|address| !present.contains(address)).collect_vec();
            if joining.is_empty() {
                break (included, needed);
            }
            chosen.extend(joining);
        };
        let owned = graph.covered(&chosen, false);
        let lost = |link: &Link| match link.relation {
            Relation::Needs => included.contains(&link.to) && !included.contains(&link.from),
            Relation::Uses => owned.contains(&link.to) && !owned.contains(&link.from),
            Relation::Runs | Relation::Configures | Relation::RunsOn => false,
        };
        none(self.links.iter().filter(|link| change.removed && lost(link)).cloned().map(PlacementConflict::Stranded)).map_err(PlanError::Conflicts)?;

        let touched = graph.consumers(&included, &owned, &present);
        let members = known.iter().filter_map(|&address| {
            let role = match (included.contains(address), needed.contains(address) && address.kind() != Kind::App, touched.contains(address)) {
                (true, ..) => Role::Included,
                (_, true, _) => Role::Required,
                (.., true) => Role::Affected,
                _ => return None,
            };
            let links = match role {
                Role::Affected => graph.outgoing.get(address).into_iter().flatten().filter(|link| consumes(link) && touched.contains(&link.to)).collect_vec(),
                Role::Included | Role::Required => {
                    let runs = graph.from(address, Relation::Runs).map(|link| &link.to);
                    runs.chain([address]).filter_map(|address| graph.incoming.get(address)).flatten().filter(|link| needed.contains(&link.from) && link.from != *address).collect()
                }
            };
            let own = [
                (named.contains(address), Reason::Chosen),
                (chosen.contains(address) && !named.contains(address), Reason::Absent),
                (role == Role::Required && owned.contains(address), Reason::Retained),
            ];
            let own = own.into_iter().filter_map(|(applies, reason)| applies.then_some(reason));
            Some((address.clone(), Member { role, because: links.into_iter().map(|link| Reason::Link((*link).clone())).chain(own).collect() }))
        });
        Ok(Selection(members.collect()))
    }
}

const fn consumes(link: &Link) -> bool { !matches!(link.relation, Relation::Runs | Relation::RunsOn) }
