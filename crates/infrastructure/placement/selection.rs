use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, Kind};

use crate::candidates::Stage;
use crate::dependencies::{Dependencies, Link, LinkIndex, Relation, reachable};
use crate::errors::{PlacementConflict, require_empty};
use crate::placement::Intent;
use crate::{PlanError, inventory::Evidence};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Component(Address),
    Command(Address),
}

impl Target {
    pub const fn address(&self) -> &Address {
        match self {
            Self::Component(address) | Self::Command(address) => address,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Role {
    Included,
    Required,
    Affected,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Reason {
    Chosen,
    Absent,
    #[serde(untagged)]
    #[display("{_0}")]
    Link(Link),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Member {
    pub role: Role,
    pub because: BTreeSet<Reason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Selection(pub BTreeMap<Address, Member>);

impl Selection {
    pub fn role(&self, address: &Address) -> Option<Role> { self.0.get(address).map(|member| member.role) }
    pub fn includes(&self, address: &Address) -> bool { self.role(address) == Some(Role::Included) }
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn affected(&self) -> impl Iterator<Item = (&Address, &BTreeSet<Reason>)> {
        self.0.iter().filter(|(_, member)| member.role == Role::Affected).map(|(address, member)| (address, &member.because))
    }
}

impl fmt::Display for Selection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|(address, Member { role, because })| writeln!(out, "{role} {address}: {}", because.iter().format(", "))) }
}

struct Graph<'link> {
    outgoing: LinkIndex<'link>,
    incoming: LinkIndex<'link>,
    present: BTreeSet<&'link Address>,
}

impl<'link> Graph<'link> {
    fn joins(&self, reached: &BTreeSet<(&'link Address, Role)>, link: &'link Link) -> bool {
        let is_included = |owner: &'link Link| reached.contains(&(&owner.from, Role::Included));
        let is_reconfigured = || matches!(link.relation, Relation::Configures | Relation::Serves) && is_included(link);
        let is_whole = || self.incoming.of(&link.to).filter(|owner| owner.relation.owns()).all(is_included);
        link.relation.owns() && (is_reconfigured() || is_whole())
    }

    fn needs(&self, address: &'link Address) -> (&'link Address, Role) {
        let unit = self.incoming.of(address).find(|link| link.relation == Relation::Runs).map_or(address, |link| &link.from);
        if [address, unit].iter().any(|part| self.present.contains(part)) { (address, Role::Required) } else { (unit, Role::Included) }
    }

    fn follow(&self, reached: &BTreeSet<(&'link Address, Role)>, (address, role): (&'link Address, Role)) -> Vec<(&'link Address, Role)> {
        let (links, users) = (self.outgoing.of(address), self.incoming.of(address));
        match role {
            Role::Included => {
                let apps = users.filter(|link| link.relation == Relation::Runs).map(|link| self.needs(&link.from));
                let joined = links.filter(|link| self.joins(reached, link)).map(|link| (&link.to, Role::Included));
                let shares = self.outgoing.of(address).filter(|link| link.relation == Relation::Needs && address.kind() != Kind::App).map(|link| (&link.to, Role::Affected));
                apps.chain(joined).chain(shares).chain([(address, Role::Required), (address, Role::Affected)]).collect()
            }
            Role::Required => links.filter(|link| link.relation.brings()).map(|link| self.needs(&link.to)).collect(),
            Role::Affected => users.filter(|link| link.relation.notifies() && self.present.contains(&link.from)).map(|link| (&link.from, Role::Affected)).collect(),
        }
    }

    fn member(&self, reached: &BTreeSet<(&'link Address, Role)>, (address, role): (&'link Address, Role), is_chosen: bool) -> Member {
        let processes = self.outgoing.of(address).filter(|link| link.relation == Relation::Runs).map(|link| &link.to);
        let needing = processes.chain([address]).flat_map(|part| self.incoming.of(part)).filter(|link| !matches!(link.relation, Relation::Follows | Relation::Reads) && link.from != *address);
        let needing = needing.filter(|link| reached.contains(&(&link.from, Role::Required)));
        let changing = self.outgoing.of(address).filter(|link| link.relation.notifies() && reached.contains(&(&link.to, Role::Affected)));
        let links = if role == Role::Affected { Either::Left(changing) } else { Either::Right(needing) };
        let own = match role {
            Role::Included if is_chosen => Some(Reason::Chosen),
            Role::Included => (!self.incoming.of(address).any(|link| self.joins(reached, link))).then_some(Reason::Absent),
            Role::Required | Role::Affected => None,
        };
        Member { role, because: links.cloned().map(Reason::Link).chain(own).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TARGETS]

impl<On: Stage> Intent<On> {
    pub fn select(&self, targets: &BTreeSet<Target>) -> Result<Self, PlanError> {
        let Self { processes, dependencies, .. } = self;
        let declared = dependencies.declared().collect::<BTreeSet<_>>();
        require_empty(targets.iter().map(Target::address).filter(|address| !declared.contains(address)).cloned().map(PlacementConflict::Unknown)).map_err(PlanError::Conflicts)?;

        let links = dependencies.indexed(|link| &link.from);
        let apps = dependencies.links.iter().filter(|link| link.relation == Relation::Runs).map(|link| (&link.to, &link.from)).collect::<BTreeMap<_, _>>();
        let preparing = processes.iter().filter(|run| run.trigger.is_preparation()).map(|run| Address::from(&run.process)).collect::<BTreeSet<_>>();
        let needs = |program: &Address| {
            let owners = apps.get(program).copied().into_iter().chain(declared.get(program).copied());
            owners.flat_map(|owner| links.of(owner)).filter(|link| link.relation.brings()).map(|link| &link.to).collect_vec()
        };
        let (components, commands): (Vec<_>, BTreeSet<_>) = targets.iter().partition_map(|target| match target {
            Target::Component(address) => Either::Left(address),
            Target::Command(address) => Either::Right(address),
        });
        let supplying = commands.iter().flat_map(|&program| needs(program).into_iter().chain(dependencies.commands.iter().filter(move |link| link.from == *program).map(|link| &link.to)));
        let supplying = supplying.filter(|address| !matches!(address.kind(), Kind::Process | Kind::Container | Kind::Daemon));
        let selected = reachable(components.into_iter().chain(supplying), |_, address| match address.kind() {
            Kind::App => links.of(address).filter(|link| link.relation == Relation::Runs).map(|link| &link.to).collect(),
            Kind::Process => {
                let prepared = links.of(address).filter(|link| link.relation == Relation::Follows && preparing.contains(&link.to) && apps.get(&link.to) == apps.get(address));
                needs(address).into_iter().chain(prepared.map(|link| &link.to)).collect()
            }
            _ => needs(address),
        });

        let owners = selected.iter().chain(&commands).filter_map(|program| apps.get(program).copied()).chain(commands.iter().copied().filter(|address| address.kind() == Kind::App));
        let owners = owners.collect::<BTreeSet<_>>();
        let includes = |address: &Address| selected.contains(address) || owners.contains(address);
        Ok(Self { dependencies: dependencies.within(includes), ..self.retained(includes) })
    }
}

// --- [CHANGES]

impl Dependencies {
    pub fn select(&self, chosen: Option<&NEBTreeSet<Address>>, evidence: &Evidence) -> Result<Selection, PlanError> {
        let (declared, units) = (self.declared().collect::<BTreeSet<_>>(), self.units(chosen));
        require_empty(units.iter().filter(|address| !declared.contains(address)).cloned().map(PlacementConflict::Unknown)).map_err(PlanError::Conflicts)?;

        let graph = Graph { outgoing: self.indexed(|link| &link.from), incoming: self.indexed(|link| &link.to), present: self.present(evidence) };
        let reached = reachable(units.iter().map(|address| (address, Role::Included)), |reached, fact| graph.follow(reached, fact));
        let first = reached.iter().copied().filter(|&(address, role)| role != Role::Required || address.kind() != Kind::App).into_grouping_map().min();
        Ok(Selection(first.into_iter().map(|fact| (fact.0.clone(), graph.member(&reached, fact, units.contains(fact.0)))).collect()))
    }

    pub(crate) fn units(&self, chosen: Option<&NEBTreeSet<Address>>) -> BTreeSet<Address> { chosen.map_or_else(|| self.roots.clone(), |chosen| chosen.iter().cloned().collect()) }
}
