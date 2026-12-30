use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, Kind};

use crate::dependencies::{Dependencies, LinkIndex, reachable};
use crate::errors::{PlacementConflict, require_empty};
use crate::links::{Effect, Link, Relation};
use crate::placement::Intent;
use crate::resources::Resources;
use crate::{PlanError, inventory::Evidence};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Change {
    #[schemars(with = "Option<BTreeSet<Address>>", length(min = 1))]
    pub chosen: Option<NEBTreeSet<Address>> = None,
    pub removed: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Component(Address),
    Command(Address),
}

impl Target {
    #[must_use]
    pub const fn address(&self) -> &Address {
        match self {
            Self::Component(address) | Self::Command(address) => address,
        }
    }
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
    kept: BTreeSet<&'link Address>,
    is_removal: bool,
}

impl<'link> Graph<'link> {
    fn joins(&self, reached: &BTreeSet<(&'link Address, Extent)>, link: &'link Link, extent: Extent) -> bool {
        let is_reached = |owner: &'link Link| reached.contains(&(&owner.from, extent));
        let is_whole = || self.incoming.of(&link.to).filter(|owner| owner.relation.has(Effect::Owns)).all(is_reached);
        let is_reconfigured = matches!(link.relation, Relation::Configures | Relation::Serves) && !self.is_removal && is_reached(link);
        link.relation.has(Effect::Owns) && !(extent == Extent::Included && self.kept.contains(&link.to)) && (is_reconfigured || is_whole())
    }

    fn needs(&self, address: &'link Address) -> (&'link Address, Extent) {
        let unit = self.incoming.of(address).find(|link| link.relation == Relation::Runs).map_or(address, |link| &link.from);
        let is_absent = !self.is_removal && ![address, unit].iter().any(|part| self.present.contains(part));
        if is_absent { (unit, Extent::Included) } else { (address, Extent::Needed) }
    }

    fn follow(&self, reached: &BTreeSet<(&'link Address, Extent)>, (address, extent): (&'link Address, Extent)) -> Vec<(&'link Address, Extent)> {
        let (links, users) = (self.outgoing.of(address), self.incoming.of(address));
        match extent {
            Extent::Included | Extent::Owned => {
                let apps = users.filter(|link| link.relation == Relation::Runs && !self.is_removal).map(|link| self.needs(&link.from));
                let joined = links.filter(|link| self.joins(reached, link, extent)).map(|link| (&link.to, extent));
                let shares = self.outgoing.of(address).filter(|link| extent == Extent::Included && link.relation == Relation::Needs && address.kind() != Kind::App);
                let lesser = [Extent::Owned, Extent::Needed, Extent::Affected].map(|lesser| (address, lesser));
                apps.chain(joined).chain(shares.map(|link| (&link.to, Extent::Affected))).chain(lesser).collect()
            }
            Extent::Needed => links.filter(|link| link.relation.has(Effect::Brings) && !(self.is_removal && link.relation.is_use())).map(|link| self.needs(&link.to)).collect(),
            Extent::Affected => users.filter(|link| link.relation.has(Effect::Notifies) && self.present.contains(&link.from)).map(|link| (&link.from, Extent::Affected)).collect(),
        }
    }

    fn member(&self, reached: &BTreeSet<(&'link Address, Extent)>, (address, extent): (&'link Address, Extent), is_chosen: bool) -> Member {
        let processes = self.outgoing.of(address).filter(|link| link.relation == Relation::Runs).map(|link| &link.to);
        let needing = processes.chain([address]).flat_map(|part| self.incoming.of(part)).filter(|link| link.relation != Relation::Follows && link.from != *address);
        let needing = needing.filter(|link| reached.contains(&(&link.from, Extent::Needed)));
        let changing = self.outgoing.of(address).filter(|link| link.relation.has(Effect::Notifies) && reached.contains(&(&link.to, Extent::Affected)));
        let is_joined = || self.incoming.of(address).any(|link| self.joins(reached, link, extent));
        let needed = |role, own: Option<Reason>| Member { role, because: needing.cloned().map(Reason::Link).chain(own).collect() };
        match extent {
            Extent::Affected => Member { role: Role::Affected, because: changing.cloned().map(Reason::Link).collect() },
            Extent::Needed => needed(Role::Required, None),
            Extent::Owned => needed(Role::Required, Some(Reason::Retained)),
            Extent::Included if is_chosen => needed(Role::Included, Some(Reason::Chosen)),
            Extent::Included => needed(Role::Included, (!is_joined()).then_some(Reason::Absent)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TARGETS]

impl<M: Clone, H: Clone> Intent<M, H> {
    pub fn select(&self, targets: &BTreeSet<Target>) -> Result<Self, PlanError> {
        let Self { resources: Resources { containers, daemons, instances, volumes }, processes, routes, entrances, dependencies } = self;
        let declared = dependencies.declared().collect::<BTreeSet<_>>();
        require_empty(targets.iter().map(Target::address).filter(|address| !declared.contains(address)).cloned().map(PlacementConflict::Unknown)).map_err(PlanError::Conflicts)?;

        let links = dependencies.indexed(|link| &link.from);
        let apps = dependencies.links.iter().filter(|link| link.relation == Relation::Runs).map(|link| (&link.to, &link.from)).collect::<BTreeMap<_, _>>();
        let preparing = processes.iter().filter(|run| run.trigger.is_task() && !run.trigger.is_deferred()).map(|run| Address::from(&run.process)).collect::<BTreeSet<_>>();
        let needs = |program: &Address| {
            let owners = apps.get(program).copied().into_iter().chain(declared.get(program).copied());
            owners.flat_map(|owner| links.of(owner)).filter(|link| link.relation.has(Effect::Brings)).map(|link| &link.to).collect_vec()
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
        Ok(Self {
            resources: Resources {
                containers: containers.iter().filter(|container| includes(&(&container.id).into())).cloned().collect(),
                daemons: daemons.iter().filter(|daemon| includes(&(&daemon.id).into())).cloned().collect(),
                instances: instances.iter().filter(|instance| includes(&instance.address())).cloned().collect(),
                volumes: volumes.iter().filter(|volume| includes(&(&volume.id).into())).cloned().collect(),
            },
            processes: processes.iter().filter(|run| includes(&(&run.process).into())).cloned().collect(),
            routes: routes.iter().filter(|routed| routed.route.target.declared().is_none_or(includes)).cloned().collect(),
            entrances: entrances.clone(),
            dependencies: dependencies.within(includes),
        })
    }
}

// --- [CHANGES]

impl Dependencies {
    pub(crate) fn units(&self, change: &Change) -> BTreeSet<Address> {
        let everything = || self.roots.iter().filter(|root| !change.removed || !self.retained.contains(*root)).cloned().collect();
        change.chosen.as_ref().map_or_else(everything, |chosen| chosen.iter().cloned().collect())
    }

    pub fn select(&self, change: &Change, evidence: &Evidence) -> Result<Selection, PlanError> {
        let (declared, units) = (self.declared().collect::<BTreeSet<_>>(), self.units(change));
        require_empty(units.iter().filter(|address| !declared.contains(address)).cloned().map(PlacementConflict::Unknown)).map_err(PlanError::Conflicts)?;

        let (outgoing, incoming) = (self.indexed(|link| &link.from), self.indexed(|link| &link.to));
        let is_released = |address: &Address| outgoing.of(address).any(|link| link.relation == Relation::Needs && link.to.kind() != Kind::Instance && units.contains(&link.to));
        let kept = self.roots.iter().chain(self.retained.iter().filter(|address| !is_released(address))).filter(|_| change.removed).collect();
        let graph = Graph { outgoing, incoming, present: self.present(evidence), kept, is_removal: change.removed };
        let everything = self.roots.iter().filter(|_| change.chosen.is_none()).map(|root| (root, Extent::Owned));
        let reached = reachable(everything.chain(units.iter().map(|address| (address, Extent::Included))), |reached, fact| graph.follow(reached, fact));

        let stranded = self.links.iter().filter(|link| {
            let gone = if link.relation.is_use() { Extent::Owned } else { Extent::Included };
            change.removed && link.relation.has(Effect::Keeps) && reached.contains(&(&link.to, gone)) && !reached.contains(&(&link.from, gone))
        });
        require_empty(stranded.cloned().map(PlacementConflict::Stranded)).map_err(PlanError::Conflicts)?;

        let furthest = reached.iter().copied().filter(|&(address, extent)| extent != Extent::Needed || address.kind() != Kind::App).into_grouping_map().max();
        Ok(Selection(furthest.into_iter().map(|fact| (fact.0.clone(), graph.member(&reached, fact, units.contains(fact.0)))).collect()))
    }
}
