use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Project;
use zirbana_firewall::{Change, Policy};

use super::Snapshot;
use super::work::machines::InstalledRules;
use super::work::steps::StepKind;
use crate::host::ownership;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn ruled_machines(&self, address: &Address) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
        self.firewalls.get(address).into_iter().flat_map(BTreeMap::keys).filter(move |machine| self.rules(address, machine.name()).is_some())
    }

    pub(crate) fn rules_on(&self, machine: &Name) -> impl Iterator<Item = (&Address, &InstalledRules)> {
        self.firewalls.keys().filter_map(move |address| Some((address, self.rules(address, machine)?)))
    }

    pub(crate) fn policy(&self, address: &Address, machine: &Name) -> &Policy { self.rules(address, machine).map_or(const { &Policy::NONE }, |rules| &rules.policy) }
    pub(crate) fn host_rules(&self, machine: &Name) -> &Policy { self.policy(&StepKind::Runtime(machine).into(), machine) }

    pub(crate) fn holds(&self, address: &Address, machine: &Name, change: Change, policy: &Policy) -> bool {
        let current = self.policy(address, machine);
        change.apply(current, policy) == *current
    }

    pub(crate) fn left_ports(&self, process: &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)> {
        let operation = process.operation();
        let left = self.ruled_machines(&operation).filter(|_| !self.replicas.contains_key(process));
        left.map(|machine| (machine.clone(), Policy::NONE)).collect()
    }

    pub(crate) fn ruled(&self, project: &Project, machine: &Name) -> BTreeMap<Address, (Uuid, &Policy)> {
        let runtime = Address::from(StepKind::Runtime(machine));
        let own = (self.rules_owner(project, &runtime, machine), self.policy(&runtime, machine));
        let recorded = self.rules_on(machine).map(|(address, rules)| (address.clone(), (rules.owner, &rules.policy)));
        recorded.chain([(runtime, own)]).collect()
    }

    pub(crate) fn rules_owner(&self, project: &Project, address: &Address, machine: &Name) -> Uuid {
        let owners = self.rules_on(machine).map(|(known, rules)| (known, rules.owner)).collect::<BTreeMap<_, _>>();
        let ruled = address.on_machine().1.iter().format("/").to_string();
        owners.get(address).copied().unwrap_or_else(|| unused_owner(ownership::owner(project), &ruled, &owners.into_values().collect()))
    }

    fn rules(&self, address: &Address, machine: &Name) -> Option<&InstalledRules> {
        let rules = self.firewalls.get(address)?.get(machine)?;
        (self.hosts.get(machine) == Some(&rules.host_key)).then_some(rules)
    }
}

fn unused_owner(namespace: Uuid, ruled: &str, taken: &BTreeSet<Uuid>) -> Uuid {
    let owner = Uuid::new_v5(&namespace, ruled.as_bytes());
    if taken.contains(&owner) { unused_owner(owner, ruled, taken) } else { owner }
}
