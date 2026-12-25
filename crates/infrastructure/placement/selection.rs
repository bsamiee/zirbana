use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::Serialize;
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
    removed: bool,
}

impl<'link> Graph<'link> {
    fn app(&self, process: &Address) -> Option<&'link Address> { self.incoming.get(process)?.iter().find(|link| link.relation == Relation::Runs).map(|link| &link.from) }

    fn held(&self, chosen: &BTreeSet<&'link Address>, stays: impl Fn(&Address) -> bool) -> BTreeSet<&'link Address> {
        reach(&self.outgoing, chosen.iter().copied(), |held, link| {
            let alone = || self.incoming.get(&link.to).into_iter().flatten().filter(|holder| holder.holds()).all(|holder| held.contains(&holder.from));
            let joins = link.holds() && (link.relation == Relation::Configures && !self.removed || alone());
            (joins && !stays(&link.to)).then_some(&link.to)
        })
    }

    fn needed(&self, held: &BTreeSet<&'link Address>) -> BTreeSet<&'link Address> {
        let running = held.iter().filter(|_| !self.removed).filter_map(|address| self.app(address));
        reach(&self.outgoing, held.iter().copied().chain(running), |_, link| (link.requires() && !(self.removed && link.relation == Relation::Uses)).then_some(&link.to))
    }

    fn completed(&self, named: BTreeSet<&'link Address>, present: &BTreeSet<&Address>) -> BTreeSet<&'link Address> {
        let grown = iter::successors(Some(named), |chosen| {
            let held = self.held(chosen, |_| false);
            let absent = self.needed(&held).into_iter().filter(|address| !self.removed && !held.contains(address) && !present.contains(address));
            let joining = absent.map(|address| self.app(address).unwrap_or(address)).filter(|address| !present.contains(address)).collect::<BTreeSet<_>>();
            (!joining.is_empty()).then(|| chosen | &joining)
        });
        grown.last().unwrap_or_default()
    }

    fn touched(&self, included: &BTreeSet<&'link Address>, owned: &BTreeSet<&'link Address>, present: &BTreeSet<&Address>) -> BTreeSet<&'link Address> {
        let shares = included.iter().filter(|address| address.kind() != Kind::App).filter_map(|address| self.outgoing.get(address)).flatten();
        let servers = shares.filter(|link| link.relation == Relation::Needs).map(|link| &link.to);
        reach(&self.incoming, owned.iter().copied().chain(servers), |_, link| (link.consumes() && present.contains(&link.from)).then_some(&link.from))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Dependencies {
    pub fn select(&self, change: &Change, evidence: &Evidence) -> Result<Selection, PlanError> {
        let graph = Graph { outgoing: self.indexed(|link| &link.from), incoming: self.indexed(|link| &link.to), removed: change.removed };
        let (declared, present, units) = (self.declared().collect::<BTreeSet<_>>(), self.present(evidence), self.units(change));
        let (named, unknown): (BTreeSet<_>, Vec<_>) = units.iter().map(|address| declared.get(address).copied().ok_or_else(|| PlacementConflict::Unknown(address.clone()))).partition_result();
        none(unknown).map_err(PlanError::Conflicts)?;

        let chosen = graph.completed(named.clone(), &present);
        let released =
            |address: &Address| graph.outgoing.get(address).into_iter().flatten().any(|link| link.relation == Relation::Needs && link.to.kind() != Kind::Instance && chosen.contains(&link.to));
        let included = graph.held(&chosen, |address| change.removed && (self.roots.contains(address) || self.retained.contains(address) && !released(address)));
        let everything = self.roots.iter().filter(|_| change.chosen.is_none()).collect::<BTreeSet<_>>();
        let owned = graph.held(&(&chosen | &everything), |_| false);
        let stranded = self.links.iter().filter(|link| {
            let gone = match link.relation {
                Relation::Uses => &owned,
                Relation::Runs | Relation::Needs | Relation::Configures | Relation::RunsOn => &included,
            };
            change.removed && link.requires() && gone.contains(&link.to) && !gone.contains(&link.from)
        });
        none(stranded.cloned().map(PlacementConflict::Stranded)).map_err(PlanError::Conflicts)?;

        let (needed, touched) = (graph.needed(&owned), graph.touched(&included, &owned, &present));
        let members = (&(&included | &needed) | &touched).into_iter().filter_map(|address| {
            let role = match (included.contains(address), needed.contains(address) && address.kind() != Kind::App, touched.contains(address)) {
                (true, ..) => Role::Included,
                (_, true, _) => Role::Required,
                (.., true) => Role::Affected,
                _ => return None,
            };
            let links = match role {
                Role::Affected => graph.outgoing.get(address).into_iter().flatten().filter(|link| link.consumes() && touched.contains(&link.to)).collect_vec(),
                Role::Included | Role::Required => {
                    let runs = graph.outgoing.get(address).into_iter().flatten().filter(|link| link.relation == Relation::Runs).map(|link| &link.to);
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
