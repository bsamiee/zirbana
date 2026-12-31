use core::mem::take;
use std::collections::btree_map::Entry;

use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::reference::{Address, Kind};
use zirbana_placement::placement::Placement;
use zirbana_state::StateFailure;

use crate::plan::Review;
use crate::state::Snapshot;
use crate::state::work::workloads::Containers;
use crate::state::work::{Outputs, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Review<'_> {
    pub(super) fn opens_release(self, state: &Snapshot) -> bool { !self.is_repair() || state.releases.pending().is_some() }

    pub(super) const fn decides_versions(self) -> bool { self.restates() && !self.is_repair() }
}

impl Snapshot {
    // --- [BEGINNING]

    pub(super) fn begin_declaration(&mut self, current: &Environment, is_whole: bool) -> Result<(), StateFailure> {
        self.leave_store(current)?;
        let mut declared = self.declaration(current);
        for machine in &mut declared.machines {
            machine.upkeep.firewall |= self.managed(machine.id.name()).firewall;
            let former = self.declared.as_ref().filter(|_| machine.upkeep.sysctls.is_empty()).and_then(|former| former.machines.find(&machine.id));
            former.into_iter().for_each(|former| machine.upkeep.sysctls.clone_from(&former.upkeep.sysctls));
        }
        if !is_whole {
            (declared.containers, declared.daemons) = self.declared.take().map_or_default(|former| (former.containers, former.daemons));
        }
        self.declared = Some(Box::new(declared));
        Ok(())
    }

    pub(super) fn adopt_records(&mut self, recovered: &Self, is_taken: impl Fn(&Address) -> bool) {
        for (name, instance) in recovered.services.instances.iter().filter(|(name, instance)| is_taken(&instance.address(name))) {
            let Entry::Vacant(entry) = self.services.instances.entry(name.clone()) else { continue };
            entry.insert(instance.clone());
            self.volumes.adopt(recovered.service_volumes(name).filter(|volume| is_taken(&volume.owner())));
        }
        self.archive_owners.extend(recovered.archive_owners.iter().filter(|(owner, _)| is_taken(owner)).map(|(owner, original)| (owner.clone(), original.clone())));
    }

    pub(super) fn place_servers(&mut self, placement: &Placement, is_taken: impl Fn(&Address) -> bool) {
        let instances = placement.resources.instances.iter().filter(|instance| is_taken(&instance.address()));
        self.services = take(&mut self.services).place(instances.clone()).0;
        instances.for_each(|instance| self.services.leave(instance));
    }

    // --- [END]

    pub(super) fn record_containers<'placed>(&mut self, placed: impl IntoIterator<Item = (&'placed Address, Containers)>) {
        for (address, containers) in placed {
            let Some(record) = self.records.get_mut(address) else { continue };
            let values = record.current.as_ref().and_then(|request| match &request.work {
                Work::Container(_) => Some(Outputs::Container(containers)),
                Work::Server(_) => Some(Outputs::Server(containers)),
                _ => None,
            });
            record.outputs_mut().zip(values).into_iter().for_each(|(recorded, values)| recorded.values = values);
        }
    }

    pub(super) fn complete_declaration(&mut self, current: &Environment, is_declared: impl Fn(&Address) -> bool, has_left: impl Fn(&Address) -> bool) -> Result<(), StateFailure> {
        self.forget(is_declared);
        self.records.retain(|address, record| !has_left(address) || !record.abandoned.is_empty() || address.kind() == Kind::Order);
        let departed = self.hosts.keys().filter(|machine| has_left(&Address::from(*machine))).cloned().collect::<Vec<_>>();
        departed.iter().for_each(|machine| self.forget_machine(machine.name()));
        self.leave_store(current)?;
        self.declared = Some(Box::new(self.declaration(current)));
        Ok(())
    }
}
