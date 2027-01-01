use jiff::Timestamp;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub host: Health = Health::Unreported,
    pub guest: Health = Health::Unreported,
    pub disks: Health = Health::Unreported,
    pub events: Option<Vec<Event>> = None,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Health {
    #[default]
    Unreported,
    Undetermined,
    Healthy,
    Impaired {
        since: Option<Timestamp>,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    pub kind: EventKind,
    pub id: Option<String> = None,
    pub description: Option<String> = None,
    pub starts: Option<Timestamp> = None,
    pub starts_by: Option<Timestamp> = None,
    pub ends: Option<Timestamp> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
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
