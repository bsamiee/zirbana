use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use zirbana::names::Name;
use zirbana::reference::{Address, Producer};
use zirbana::resource::connection::Property;
use zirbana_placement::reach::Host as Located;
use zirbana_placement::services::ShareKind;
use zirbana_provisioning::graph::{Action, Wait};

use super::Deploying;
use super::hosts::Host;
use crate::DeploymentError;
use crate::grants::imports::{Imports, MissingImport};
use crate::grants::reach::{self, Servers};
use crate::grants::{Grants, Settlement, logins};
use crate::network::connectivity::Connections;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) fn located(&self) -> Result<BTreeMap<Name, Located>, DeploymentError> {
        let connected = self.hosts.iter().filter_map(|(&name, host)| {
            let connection = host.runtime.get().map(|runtime| &runtime.connection).or_else(|| Some(&host.standing?.connection))?;
            Some((name, host.facts()?, connection))
        });
        reach::hosts((self.operator.document, self.named), (self.inventory, &self.claim.state()), connected)
    }

    pub(super) async fn imports(&self, host: &Host<'_>, owner: &Address, connections: &Connections<'_, '_>) -> Result<Imports, DeploymentError> {
        self.grants.supply(owner, (&host.machine.id, &host.ready()?.docker, &self.operator.project), connections.access()).await
    }

    pub(super) fn withheld(&self) -> BTreeMap<Address, BTreeMap<Producer, Wait>> {
        let awaited = |missing: &BTreeSet<MissingImport>| missing.iter().map(|import| (import.contract.clone().into(), Wait::Success)).collect();
        self.missing.iter().filter(|(owner, _)| self.includes(owner)).map(|(owner, missing)| (owner.clone(), awaited(missing))).collect()
    }

    pub(super) async fn publish_grants(&self, is_ended: bool) -> Vec<DeploymentError> {
        if !self.grants.is_used() {
            return Vec::new();
        }
        let issuing = (!is_ended).then(|| {
            Box::pin(async {
                logins::admit(&self.operator, self.named, self.claim, self.grants.logins()).await?;
                logins::settle(self.run, &self.operator, self.named, self.claim).await
            })
        });
        let issued = OptionFuture::from(issuing).await.unwrap_or_else(|| Ok(Vec::new()));
        let unissued = issued.map_or_else(|error| vec![error], |failed| failed.into_iter().map(|(address, error)| error.at(address)).collect());
        unissued.into_iter().chain(self.settle_grants().await.err()).collect()
    }

    async fn settle_grants(&self) -> Result<(), DeploymentError> {
        let (state, hosts) = (self.claim.state(), self.located()?);
        let paths = reach::paths(&self.placement, &state, &hosts, &self.grants);
        let servers = Servers { project: &self.operator.project, placement: &self.placement, state: &state, hosts: &hosts, paths: &paths };
        let stands = |object: &&Address| state.record(object).is_some_and(|record| record.live().any(|request| request.action != Action::Remove));
        let shares = || self.placement.resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| matches!(share.kind, ShareKind::Database { .. }));
        let objects = state.grants.keys().filter(stands).map(|object| {
            let names = shares().filter(|share| share.owner == *object).map(|share| (Property::Database, share.object().to_owned()));
            Ok((object.clone(), (names.collect(), servers.of(object)?)))
        });
        let objects = objects.collect::<Result<_, DeploymentError>>()?;
        let settlement = Settlement { hosts, objects, uses: Grants::current_uses(&state)? };
        self.grants.settle(&self.operator, self.claim, settlement).await
    }
}
