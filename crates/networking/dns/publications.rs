use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, Progress};

use crate::errors::DnsError;
use crate::propagation::{Propagation, deadline, propagation};
use crate::records::{RecordSet, Ttl};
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
    #[must_use]
    pub fn outlived_by(&self) -> Option<Duration> {
        const AUTOMATIC: Duration = Duration::from_mins(5);
        let replaced = self.previous.iter().filter(|set| !set.is_proxied() && !self.desired.contains(set));
        replaced.map(|set| if let Ttl::Seconds(seconds) = set.ttl() { Duration::from_secs(seconds.into()) } else { AUTOMATIC }).max()
    }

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
            match self.managed()?.status(operation).await? {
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
        let observe = async || match self.confirm(publication, &operations, deadline.saturating_duration_since(Instant::now())).await? {
            Progress::Finished | Progress::Expired => Ok(()),
            Progress::Pending { after } => Err(DnsError::Unconfirmed { zone: self.zone.observed.domain.clone(), after }),
            Progress::Failed { reason } | Progress::Awaiting(reason) => Err(DnsError::protocol("complete the DNS change")(reason)),
        };
        observe
            .retry(ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)))
            .when(|error| matches!(error, DnsError::Unconfirmed { .. }))
            .adjust(|error, delay| {
                let after = if let DnsError::Unconfirmed { after, .. } = error { *after } else { None };
                after.or(delay).filter(|wait| Instant::now() + *wait < deadline)
            })
            .await
    }
}
