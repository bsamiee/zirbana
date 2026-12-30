use async_trait::async_trait;
use azure_core::http::Url;
use futures::future::join;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{Resource, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Observation, ProviderError, Refusal};

use super::PROVIDER;
use crate::health::{Event, EventKind, Health, Monitor, Report};
use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AvailabilityStatus {
    availability_state: Option<AvailabilityState>,
    context: Option<Context>,
    summary: Option<String>,
    #[serde(rename = "occuredTime")]
    since: Option<Timestamp>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum AvailabilityState {
    Available,
    Degraded,
    Unavailable,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum Context {
    #[serde(rename = "Platform Initiated")]
    Platform,
    #[serde(rename = "VM Initiated")]
    Guest,
    #[serde(other)]
    Customer,
}

impl AvailabilityStatus {
    fn host(&self) -> Health {
        match (self.availability_state, self.context) {
            (Some(AvailabilityState::Available | AvailabilityState::Degraded), _) => Health::Healthy,
            (Some(AvailabilityState::Unavailable), Some(Context::Platform)) => self.impairment(),
            (Some(AvailabilityState::Unavailable | AvailabilityState::Unknown) | None, _) => Health::Undetermined,
        }
    }

    fn crash(&self) -> Option<Health> { (self.availability_state == Some(AvailabilityState::Unavailable) && self.context == Some(Context::Guest)).then(|| self.impairment()) }

    fn impairment(&self) -> Health { Health::Impaired { since: self.since, reason: self.summary.clone() } }

    fn degradation(&self) -> Option<Event> {
        (self.availability_state == Some(AvailabilityState::Degraded)).then(|| Event { kind: EventKind::Degradation, description: self.summary.clone(), starts: self.since, .. })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceView {
    vm_agent: Option<Agent>,
    maintenance_redeploy_status: Option<Maintenance>,
}

#[derive(Deserialize)]
struct Agent {
    #[serde(default)]
    statuses: Vec<AgentStatus>,
}

#[derive(Deserialize)]
struct AgentStatus {
    code: String,
}

impl Agent {
    fn health(&self) -> Health { if self.statuses.iter().any(|status| status.code == "ProvisioningState/succeeded") { Health::Healthy } else { Health::Undetermined } }
}

#[derive(Deserialize)]
struct Maintenance {
    #[serde(rename = "maintenanceWindowStartTime")]
    starts: Option<Timestamp>,
    #[serde(rename = "maintenanceWindowEndTime")]
    ends: Option<Timestamp>,
    #[serde(rename = "lastOperationMessage")]
    message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Monitor<Machine> for Subscription {
    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let id = &machine.identity.id;
        let view = view_url(self, id, &["instanceView"], VIRTUAL_MACHINES.version)?;
        let availability = view_url(self, id, &["providers", "Microsoft.ResourceHealth", "availabilityStatuses", "current"], "2026-07-01")?;
        let (view, availability) = join(self.client.find::<InstanceView>(&view), self.client.find::<Resource<AvailabilityStatus>>(&availability)).await;
        let InstanceView { vm_agent, maintenance_redeploy_status } = view?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let availability = availability?.and_then(|resource| resource.properties);
        let planned = maintenance_redeploy_status.filter(|maintenance| maintenance.starts.is_some());
        let planned = planned.map(|Maintenance { starts, ends, message }| Event { kind: EventKind::Reboot, description: message, starts, ends, .. });
        Ok(Report {
            host: availability.as_ref().map_or_default(AvailabilityStatus::host),
            guest: availability.as_ref().and_then(AvailabilityStatus::crash).unwrap_or_else(|| vm_agent.as_ref().map_or_default(Agent::health)),
            events: Some(planned.into_iter().chain(availability.as_ref().and_then(AvailabilityStatus::degradation)).collect()),
            ..
        })
    }
}

fn view_url(subscription: &Subscription, id: &str, path: &[&str], version: &str) -> Result<Url, ProviderError> {
    let mut url = subscription.url(VIRTUAL_MACHINES, id)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, id))?.extend(path);
    url.query_pairs_mut().clear().append_pair("api-version", version);
    Ok(url)
}
