use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::POOLER;

use super::RemovalError;
use super::discovery::Runtime;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::ownership::unit;
use crate::record::Record;
use crate::services::{ServiceTarget, seaweedfs, valkey};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Stored<'state> {
    instance: &'state Name,
    engine: ServiceEngine,
    name: &'state str,
    machine: Option<&'state Name>,
    is_alone: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'state> Stored<'state> {
    pub(super) fn find(state: &'state Snapshot, owner: &Address, declared: &BTreeSet<Address>, selected: &BTreeSet<String>) -> Option<Self> {
        let Record { instances } = &state.contents.record;
        let (instance, name) = state.contents.record.home(owner)?;
        let ownership = instances.get(instance)?.ownership.as_deref()?;
        let machine = state.contents.volumes.get(instance);
        let is_alone = machine.is_some() && !declared.contains(&state.contents.record.address(instance)) && ownership.shares.values().all(|share| selected.contains(&share.to_string()));
        Some(Self { instance, engine: ownership.engine, name, machine, is_alone })
    }

    fn docker<'runtime>(&self, machines: &'runtime BTreeMap<Id<{ Kind::Machine }>, Runtime>) -> Result<Option<&'runtime Docker>, RemovalError> {
        let runtime = |name: &Name| machines.iter().find(|(machine, _)| machine.name() == name).map(|(_, runtime)| &runtime.docker);
        self.machine.map(|name| runtime(name).ok_or_else(|| RemovalError::refused(format!("machine:{name} holds it and was not reached")))).transpose()
    }

    pub(super) async fn describe(&self, state: &Snapshot, project: &Project, machines: &BTreeMap<Id<{ Kind::Machine }>, Runtime>) -> Result<Option<String>, DeploymentError> {
        let volume = project.container_name(self.instance);
        match self.docker(machines)? {
            Some(docker) if self.is_alone => Ok(docker.volume(&volume).await?.map(|held| format!("volume {}", held.name))),
            _ => Ok(Some(format!("{} of {}", self.name, state.contents.record.address(self.instance)))),
        }
    }

    pub(super) async fn dispose(
        &self,
        state: &Snapshot,
        (project, accounts): (&Project, &Accounts),
        machines: &BTreeMap<Id<{ Kind::Machine }>, Runtime>,
        bound: NonZero<usize>,
    ) -> Result<(), DeploymentError> {
        let Some(docker) = self.docker(machines)? else { return crate::hosted::dispose(&state.contents.record.address(self.instance), self.name, accounts, state, bound).await };
        if self.is_alone {
            for part in [Some(POOLER), None] {
                let name = unit(project, self.instance, part)?;
                if docker.container(&name).await?.is_some() {
                    docker.stop_and_remove(&name).await?;
                }
            }
            return Ok(docker.remove_volume(&project.container_name(self.instance)).await?);
        }
        let target = ServiceTarget { docker, project, stored: state.contents.record.stored(self.instance)?, bound };
        match self.engine {
            ServiceEngine::Postgres => Ok(target.postgres()?.drop_database(self.name, &crate::services::postgres::role_names(self.name)).await?),
            ServiceEngine::Seaweedfs => seaweedfs::dispose(target, self.name).await,
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::dispose(target, self.name).await,
            engine => Err(RemovalError::refused(format!("{engine} keeps no data that can be selected")).into()),
        }
    }

    pub(super) fn forget(&self, next: &mut Snapshot) {
        let address = next.contents.record.address(self.instance);
        if self.is_alone {
            next.contents.record.instances.remove(self.instance);
            next.contents.volumes.remove(self.instance);
            next.records.retain(|held, _| !address.contains(held));
        } else if let Some(held) = next.contents.record.instances.get_mut(self.instance) {
            held.ownership.iter_mut().for_each(|ownership| drop(ownership.shares.remove(self.name)));
            let roles = crate::services::postgres::role_names(self.name);
            held.shares.retain(|login, _| login != self.name && roles.iter().all(|role| role != login));
        }
    }
}
