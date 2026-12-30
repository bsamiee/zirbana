use std::collections::BTreeMap;

use futures::future::{OptionFuture, join_all};
use zirbana::reference::{Address, Producer};
use zirbana_provisioning::graph::Wait;

use super::Deploying;
use crate::DeploymentError;
use crate::grants::imports::MissingImport;
use crate::machines::configuration;
use crate::services::hosted;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) fn withheld(&self) -> BTreeMap<Address, BTreeMap<Producer, Wait>> {
        let awaited = |import: &MissingImport| (import.contract.clone().into(), import.wait());
        self.missing.iter().filter(|(owner, _)| self.includes(owner)).map(|(owner, missing)| (owner.clone(), missing.iter().map(awaited).collect())).collect()
    }

    pub(super) async fn settle_grants(&self, (is_ended, is_complete): (bool, bool)) -> Vec<DeploymentError> {
        if !self.grants.is_used() {
            return Vec::new();
        }
        let ready = || self.hosts.values().filter_map(|host| Some((host.machine, host.reported().ok()?)));
        let declared = |state: &Snapshot| self.grants.declaration(&self.operator, &self.connectivity_with(state, |_| None), self.claim.scope().clone());
        let failures = loop {
            let observed = self.grants.observe(self.claim, &declared(&self.claim.state())).await;
            let admitted = self.claim.state();
            let connectivity = &self.connectivity_with(&admitted, |_| None);
            let opening = ready().map(|(machine, reported)| configuration::open_firewall(self.claim, connectivity, machine, reported));
            let admitting = [self.admit_connections(connectivity).await, Box::pin(hosted::admit_borrowers(&self.operator, self.claim, self.named)).await];
            let unopened = join_all(opening).await.into_iter().chain(admitting.map(|admitted| admitted.map(|()| None))).filter_map(Result::err);
            let settled = self.grants.settle((self.run, &self.operator, self.named, self.claim), &declared(&self.claim.state()), !is_ended).await;
            let failures = observed.err().map(DeploymentError::from).into_iter().chain(unopened).chain(settled).collect::<Vec<_>>();
            if !failures.is_empty() || self.claim.state().lent_sources().eq(admitted.lent_sources()) {
                break failures;
            }
        };
        let state = self.claim.state();
        let connectivity = &self.connectivity_with(&state, |_| None);
        let closing = ready().filter(|_| is_complete).map(|(machine, reported)| configuration::settle_firewall(self.claim, connectivity, machine, reported));
        let settled = OptionFuture::from(is_complete.then(|| self.settle_connections(connectivity))).await.and_then(Result::err);
        failures.into_iter().chain(join_all(closing).await.into_iter().filter_map(Result::err)).chain(settled).collect()
    }
}
