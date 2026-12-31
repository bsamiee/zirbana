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
            Err(DeploymentError::stale(self.name(), reason))
        })?;
        let mut ready = graph.changes().filter(|change| self.readiness(&change.address) == Readiness::Ready);
        ready.try_for_each(|change| grants.require_receipts(&change.address.owner(), change.work.requirements().imports, self.name()))?;
        Ok(grants)
    }
}

impl Deploying<'_> {
    pub(super) async fn settle_grants(&self, issues: bool, conclusion: Conclusion) -> Result<(), DeploymentError> {
        if !self.grants.is_used() {
            return Ok(());
        }
        let ready = || self.hosts.values().filter(|host| host.reported().is_ok());
        let declared = |state: &Snapshot| self.grants.declaration(&self.connectivity(state), self.claimed.claim.scope().clone());
        let settled = loop {
            let observed = self.grants.observe(self.claimed.claim, &declared(&self.claimed.state())).await.map_err(DeploymentError::from);
            let known = self.claimed.state();
            let opened = self.rule_hosts(Change::Open, ready()).await;
            let admitted = Box::pin(self.claimed.admit_borrowers()).await;
            let settled = self.grants.settle(&self.claimed, &declared(&self.claimed.state()), |_| issues).await;
            let settled = DeploymentError::collected::<(), ()>([observed, opened, admitted, settled]);
            if settled.is_err() || self.claimed.state().lent_sources().eq(known.lent_sources()) {
                break settled;
            }
        };
        let closed = if conclusion == Conclusion::Complete { self.rule_hosts(Change::Set, ready()).await } else { Ok(()) };
        DeploymentError::collected([settled, closed])
    }
}
