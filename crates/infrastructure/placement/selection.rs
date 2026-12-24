use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use petgraph::Direction::Incoming;
use petgraph::graph::{DiGraph, EdgeReference, NodeIndex};
use petgraph::visit::{Dfs, EdgeFiltered, EdgeRef, Reversed, Visitable, Walker};
use serde::Serialize;
use zirbana::errors::{Site, grouped};
use zirbana::reference::{Id, Kind};

use crate::PlanError;
use crate::dependencies::{Address, Dependencies, Link, Relation};
use crate::errors::none;
use crate::scheduling::Workload;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Deploy,
    Resize,
    RollBack,
    Remove,
}

impl Operation {
    const fn needs(self, relation: Relation) -> bool { relation.needs() && (relation.holds() || !matches!(self, Self::Remove)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Role {
    Included,
    Required,
    Affected,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("chosen")]
    Chosen,
    #[display("stays after its app is removed")]
    Retained,
    #[serde(untagged)]
    Link(Link),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub role: Role,
    pub because: BTreeSet<Reason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Selection {
    pub operation: Operation,
    pub addresses: BTreeMap<Address, Member>,
}

impl Selection {
    #[must_use]
    pub fn role(&self, address: impl Into<Address>) -> Option<Role> { self.addresses.get(&address.into()).map(|member| member.role) }

    #[must_use]
    pub fn needs(&self, address: impl Into<Address>) -> bool { matches!(self.role(address), Some(Role::Included | Role::Required)) }
}

impl fmt::Display for Selection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.addresses.iter().try_for_each(|(address, Member { role, because })| writeln!(out, "{role} {address}: {}", because.iter().format(", ")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Dependencies {
    pub fn select(&self, apps: &NEBTreeSet<Id<{ Kind::App }>>, operation: Operation) -> Result<Selection, PlanError> {
        let links = self.links();
        let addresses = links.iter().flat_map(|link| [&link.from, &link.to]).collect::<BTreeSet<_>>().into_iter().collect_vec();
        let position = |address: &Address| addresses.binary_search(&address).ok().map(NodeIndex::<u32>::new);
        let placed = |app: &Id<{ Kind::App }>| position(&app.clone().into()).ok_or_else(|| Site::from(app).refuse("runs nothing in this environment"));
        let (chosen, absent): (BTreeSet<_>, Vec<_>) = apps.iter().map(placed).partition_result();
        none(absent).map_err(PlanError::Refused)?;
        let graph = DiGraph::<(), &Link>::from_edges(links.iter().filter_map(|link| Some((position(&link.from)?, position(&link.to)?, link))));
        let reached = |starts: Vec<_>, follows: &dyn Fn(Relation) -> bool| {
            let followed = EdgeFiltered::from_fn(&graph, |edge: EdgeReference<'_, &Link>| follows(edge.weight().relation));
            Dfs::from_parts(starts, graph.visit_map()).iter(&followed).collect::<BTreeSet<_>>()
        };
        let consuming = EdgeFiltered::from_fn(&graph, |edge: EdgeReference<'_, &Link>| edge.weight().relation.consumes());
        let consumers = |starts: Vec<_>| Dfs::from_parts(starts, graph.visit_map()).iter(Reversed(&consuming)).collect::<BTreeSet<_>>();

        let kept = graph.node_indices().filter(|node| addresses.get(node.index()).is_some_and(|address| self.keeps(operation, address)));
        let elsewhere = graph.externals(Incoming).filter(|node| !chosen.contains(node)).chain(kept).collect();
        let held = reached(chosen.iter().copied().collect(), &Relation::holds);
        let included = &held - &reached(elsewhere, &Relation::holds);
        let present = reached(included.iter().copied().collect(), &|relation| operation.needs(relation));
        let consumers = consumers(held.iter().copied().collect());
        let affected = &(&consumers - &held) - &present;

        let stranded = graph.edge_references().filter(|edge| {
            let relation = edge.weight().relation;
            matches!(operation, Operation::Remove) && relation.consumes() && !relation.holds() && held.contains(&edge.target()) && !held.contains(&edge.source())
        });
        none(stranded.map(|edge| (*edge.weight()).clone())).map_err(PlanError::Stranded)?;

        let role = |node: &NodeIndex| match (included.contains(node), present.contains(node), affected.contains(node)) {
            (true, ..) => Some(Role::Included),
            (_, true, _) => Some(Role::Required),
            (.., true) => Some(Role::Affected),
            _ => None,
        };
        let explained = graph.edge_references().filter_map(|edge| {
            let link = *edge.weight();
            let address = match (role(&edge.source()), role(&edge.target())) {
                (Some(Role::Included), Some(Role::Included)) if link.relation.holds() => &link.to,
                (Some(Role::Included | Role::Required), Some(Role::Required)) if operation.needs(link.relation) => &link.to,
                (Some(Role::Affected), _) if link.relation.consumes() && consumers.contains(&edge.target()) => &link.from,
                _ => return None,
            };
            Some((address, [Reason::Link(link.clone())]))
        });
        let mut because = grouped::<_, _, BTreeSet<_>>(explained);
        let members = graph.node_indices().zip(&addresses).filter_map(|(node, &address)| {
            let role = role(&node)?;
            let retained = matches!((operation, role), (Operation::Remove, Role::Required)) && self.retains(address);
            let own = [(chosen.contains(&node), Reason::Chosen), (retained, Reason::Retained)].into_iter().filter_map(|(holds, reason)| holds.then_some(reason));
            Some((address.clone(), Member { role, because: because.remove(address).into_iter().flatten().chain(own).collect() }))
        });
        Ok(Selection { operation, addresses: members.collect() })
    }

    fn keeps(&self, operation: Operation, address: &Address) -> bool {
        let app = matches!(address, Address::App(_) | Address::Route { .. } | Address::Workload(Workload::Process(_)));
        match operation {
            Operation::Deploy => false,
            Operation::Resize | Operation::RollBack if app => self.links().iter().any(|link| link.relation == Relation::RunsOnce && link.to == *address),
            Operation::Resize | Operation::RollBack => !matches!(address, Address::Machine(_)),
            Operation::Remove => !app && (self.retains(address) || !matches!(address, Address::Resource(_) | Address::Workload(Workload::Instance(_)))),
        }
    }
}
