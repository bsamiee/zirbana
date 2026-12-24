use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, Progress, ProviderError};

use crate::errors::DnsError;
use crate::propagation::{Propagation, deadline, propagation};
use crate::records::RecordSet;
use crate::zones::{Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub zone: Observation<Zone>,
    pub owner: Uuid,
    pub previous: Vec<RecordSet>,
    pub desired: Vec<RecordSet>,
}

impl Publication {
    fn withdrawn(&self) -> impl Iterator<Item = &RecordSet> {
        let is_plain = |set: &RecordSet| !set.is_proxied() && set.values().iter().all(|data| data.ip_addr().is_some());
        let is_replaced = move |set: &RecordSet| is_plain(set) && self.desired.iter().all(|new| is_plain(new) && new.key() != set.key());
        self.previous.iter().filter(move |set| self.desired.is_empty() || is_replaced(set))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn publish(&self, publication: &Publication, resumed: bool) -> Result<Vec<Operation>, DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", publication.zone.observed.domain)))?;
        match self.provider {
            Some(_) => self.apply(&self.plan(publication.owner, &publication.previous, &publication.desired, resumed).await?).await,
            None => Ok(Vec::new()),
        }
    }

    pub async fn progress(&self, operations: &[Operation]) -> Result<Progress, DnsError> {
        for operation in operations {
            match self.status(operation).await? {
                Progress::Finished | Progress::Expired => {}
                unsettled => return Ok(unsettled),
            }
        }
        Ok(Progress::Finished)
    }

    pub async fn confirm(&self, publication: &Publication, operations: &[Operation], within: Duration) -> Result<Progress, DnsError> {
        let progress = self.progress(operations).await?;
        if progress != Progress::Finished {
            return Ok(progress);
        }
        let zone = &self.zone.observed;
        let served = propagation(zone, &publication.desired, within).await?;
        let retired = publication.withdrawn().cloned().collect::<Vec<_>>();
        let withdrawn = propagation(zone, &retired, within).await?;
        let is_settled = served.iter().all(Propagation::is_published) && withdrawn.iter().all(Propagation::is_withdrawn);
        Ok(if is_settled { Progress::Finished } else { Progress::Pending { after: None } })
    }

    pub async fn settle(&self, publication: &Publication, resumed: bool, within: Duration) -> Result<(), DnsError> {
        let deadline = deadline(within)?;
        let operations = self.publish(publication, resumed).await?;
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).build();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let domain = &self.zone.observed.domain;
            match self.confirm(publication, &operations, remaining).await? {
                Progress::Finished | Progress::Expired => return Ok(()),
                Progress::Failed { reason } => return Err(DnsError::protocol("complete the DNS change")(reason)),
                _ if remaining.is_zero() => return Err(DnsError::Unconfirmed(domain.clone())),
                Progress::Pending { after } => sleep(after.or_else(|| delays.next()).unwrap_or_default().min(remaining)).await,
                Progress::Awaiting(step) => return Err(ProviderError::unread(domain)(ProviderError::sdk(self.managed()?.provider(), "complete the DNS change")(step)).into()),
            }
        }
    }
}
