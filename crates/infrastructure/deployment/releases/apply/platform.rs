use std::collections::BTreeMap;

use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;

use super::Deploying;
use super::hosts::Runtime;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::{ContainerHost, Platform};
use crate::errors::refused;
use crate::grants::Grants;
use crate::machines::connections::unreached;
use crate::machines::hosts::Reached;
use crate::network::connectivity::hosts::Reports;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::release::ReleaseVersion;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Platform for Deploying<'_> {
    fn operator(&self) -> &Operator<'_> { &self.claimed }

    fn placement(&self) -> &Placement { &self.placement }

    fn evidence(&self) -> Evidence { self.claimed.evidence(self.inventory, &self.claimed.state()) }

    fn reports(&self) -> Reports<'_> { Reports::from(self.inventory).refreshed(self.hosts.iter().filter_map(|(&name, host)| Some((name, host.facts()?)))) }

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> {
        let known = self.hosts.values().filter_map(|host| {
            let connected = host.runtime.get().map(|runtime| runtime.connection.config().host.to_string());
            Some((host.machine.id.clone(), connected.or_else(|| Reached::host(host.machine, host.planned))?))
        });
        known.collect()
    }

    fn container_host(&self, on: &ComputeTarget) -> Result<ContainerHost<'_>, DeploymentError> {
        let machine = on.try_as_machine_ref().ok_or_else(|| refused(&on.into(), "is no machine"))?;
        let host = self.host(machine.name()).map_err(|error| unreached(on, error))?;
        let Runtime { docker, daemon, observed, devices, .. } = host.ready().map_err(|error| unreached(on, error))?;
        Ok(ContainerHost { machine: &host.machine.id, docker, daemon, observed, devices, facts: host.facts() })
    }

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool {
        self.apps.get(app.name()).and_then(|app| app.declared).is_some_and(|(_, contents)| contents == release.contents)
    }

    async fn sources(&self, _: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError> { Ok((&self.claimed.secrets, &self.grants)) }
}
