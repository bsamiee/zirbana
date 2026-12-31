use futures::future::join_all;
use itertools::Itertools;
use zirbana_firewall::Change;
use zirbana_provisioning::graph::Graph;

use super::{Conclusion, Deploying};
use crate::DeploymentError;
use crate::application::Platform;
use crate::grants::Grants;
use crate::plan::graph::{Planning, Readiness};
use crate::state::work::Infrastructure;
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planning<'_> {
    pub(super) async fn begin_grants(&self, claim: &Claim, graph: &Graph<Infrastructure>) -> Result<Grants, DeploymentError> {
        let lending = self.grants.declaration(&self.connectivity, claim.scope().clone());
        let grants = Box::pin(self.grants.begin(claim, &lending)).await?;
        let stranded = lending.stranded(&claim.state().grants).into_iter().find(|(object, _)| self.review.restates() && self.refusals.of(object).is_none());
        stranded.map_or(Ok(()), |(object, users)| {
            let reason = format!("{object} came into use by {}, and this plan leaves out its public route", users.iter().format(" and "));
            Err(DeploymentError::Stale { environment: self.name().clone(), reason })
        })?;
        let mut ready = graph.changes().filter(|change| self.readiness(&change.address) == Readiness::Ready);
        ready.try_for_each(|change| grants.require_receipts(&change.address.root().clone().into(), change.work.requirements().imports, self.name()))?;
        Ok(grants)
    }
}

impl Deploying<'_> {
    pub(super) async fn settle_grants(&self, issues: bool, conclusion: Conclusion) -> Vec<DeploymentError> {
        if !self.grants.is_used() {
            return Vec::new();
        }
        let ready = || self.hosts.values().filter_map(|host| Some((host.machine, host.reported().ok()?)));
        let declared = |state: &Snapshot| self.grants.declaration(&self.connectivity(state), self.claimed.claim.scope().clone());
        let mut failures = loop {
            let observed = self.grants.observe(self.claimed.claim, &declared(&self.claimed.state())).await;
            let admitted = self.claimed.state();
            let connectivity = &self.connectivity(&admitted);
            let opening = ready().map(|(machine, reported)| self.claimed.rule_host(connectivity, machine, reported, Change::Open));
            let admitting = [self.admit_connections(connectivity).await, Box::pin(self.claimed.admit_borrowers()).await];
            let unopened = join_all(opening).await.into_iter().map(|opened| opened.map(drop)).chain(admitting).filter_map(Result::err);
            let settled = self.grants.settle(&self.claimed, &declared(&self.claimed.state()), |_| issues).await;
            let failures = observed.err().map(DeploymentError::from).into_iter().chain(unopened).chain(settled.err()).collect::<Vec<_>>();
            if !failures.is_empty() || self.claimed.state().lent_sources().eq(admitted.lent_sources()) {
                break failures;
            }
        };
        if conclusion == Conclusion::Complete {
            let state = self.claimed.state();
            let connectivity = &self.connectivity(&state);
            let settled = self.settle_connections(connectivity).await;
            let closing = ready().map(|(machine, reported)| self.claimed.rule_host(connectivity, machine, reported, Change::Set));
            failures.extend(join_all(closing).await.into_iter().filter_map(Result::err).chain(settled.err()));
        }
        failures
    }
}
