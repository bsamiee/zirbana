use async_trait::async_trait;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Observation, ProviderError, Resource, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Monitor<T: Resource>: Scope {
    async fn health(&self, _: &Observation<T>) -> Result<Report, ProviderError> { Ok(Report::default()) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Report {
    pub host: Health = Health::Unreported,
    pub guest: Health = Health::Unreported,
    pub disks: Health = Health::Unreported,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<Event>> = None,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Health {
    #[default]
    Unreported,
    Undetermined,
    Healthy,
    Impaired {
        #[schemars(with = "Option<String>")]
        since: Option<Timestamp>,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Event {
    pub kind: EventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String> = None,
    #[schemars(with = "Option<String>")]
    pub starts: Option<Timestamp> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub starts_by: Option<Timestamp> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub ends: Option<Timestamp> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum EventKind {
    Degradation,
    Maintenance,
    Migration,
    Reboot,
    Retirement,
    Stop,
}
