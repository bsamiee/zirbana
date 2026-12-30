use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zirbana::backups::{ArchiveDeletion, BackupSchedule, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::quantities::{Duration, Interval};
use zirbana::reference::{Address, Kind, Rewriter};
use zirbana::telemetry::{Collection, Scrape, Telemetry};
use zirbana_backup::Subject;
use zirbana_state::records::Fingerprint;

use super::{Infrastructure, Rewrite};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DUTIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Duty {
    pub release: String,
    pub platform: Option<String>,
    pub assignment: Assignment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Assignment {
    Relay(BTreeSet<Address>),
    Archive(ArchiveSchedule),
    BaseBackup(BaseBackupSchedule),
    Sanitize(SanitizationSchedule),
    Prune(StoreRetention),
    Supervise(String),
    Monitor(Box<MonitorSettings>),
}

impl Assignment {
    pub(crate) const fn duty(&self) -> HostDuty {
        match self {
            Self::Relay(_) => HostDuty::OutboxRelay,
            Self::Archive(_) => HostDuty::Backup,
            Self::BaseBackup(_) => HostDuty::BaseBackup,
            Self::Sanitize(_) => HostDuty::BackupSanitized,
            Self::Prune(_) => HostDuty::BackupPrune,
            Self::Supervise(_) => HostDuty::Supervisor,
            Self::Monitor(_) => HostDuty::Monitor,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MonitorSettings {
    pub collecting: Option<CollectionSettings>,
    pub alerting: Option<Fingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionSettings {
    pub collection: Collection,
    pub telemetry: Option<Telemetry>,
    pub credentials: Option<Fingerprint>,
    pub prometheus: Vec<Scrape>,
}

// --- [ARCHIVES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveSchedule {
    pub resources: BTreeSet<ArchivedAddress>,
    pub every: Interval,
    pub within: Duration,
    pub lock: Option<Duration>,
    pub store: ArchiveStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BaseBackupSchedule {
    pub servers: BTreeSet<Address>,
    pub continuous: Continuous,
    pub store: ArchiveStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SanitizationSchedule {
    pub resources: BTreeMap<Address, Fingerprint>,
    pub every: Interval,
    pub within: Duration,
    pub store: ArchiveStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoreRetention {
    pub stores: Vec<RetentionPolicy>,
    pub protected: BTreeSet<Subject>,
}

impl StoreRetention {
    pub(crate) fn tightens(&self, prior: &Self) -> bool {
        let held = |store: &ArchiveStore| prior.stores.iter().find(|policy| policy.store.settings == store.settings).or_else(|| prior.stores.first());
        self.stores.iter().any(|policy| held(&policy.store).is_none_or(|prior| policy.tightens(prior)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetentionPolicy {
    pub is_former: bool,
    pub folders: BTreeMap<ArchiveFolder, Retention>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous: Option<ServerRetention>,
    pub deletion: ArchiveDeletion,
    pub store: ArchiveStore,
}

impl RetentionPolicy {
    fn tightens(&self, prior: &Self) -> bool {
        let is_shorter = |(folder, retention): (&ArchiveFolder, &Retention)| prior.folders.get(folder).is_none_or(|prior| retention.schedule.keep < prior.schedule.keep);
        let is_continuous = self.continuous.as_ref().is_some_and(|next| prior.continuous.as_ref().is_none_or(|prior| next.policy.keep < prior.policy.keep));
        self.folders.iter().any(is_shorter) || is_continuous
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerRetention {
    pub servers: BTreeSet<Address>,
    pub policy: Continuous,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveStore {
    pub name: String,
    pub settings: Fingerprint,
    pub credentials: Fingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum ArchiveFolder {
    Backups,
    Continuous,
    Sanitized,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Retention {
    pub schedule: BackupSchedule,
    pub subjects: BTreeSet<Subject>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Deref, derive_more::Display, derive_more::From)]
#[serde(transparent)]
pub struct ArchivedAddress(pub Address);

impl zirbana::reference::Rewrite<Infrastructure> for ArchivedAddress {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        match self.0.kind() {
            Kind::Bucket | Kind::Volume => self,
            _ => Self(rewriter.address(self.0)),
        }
    }
}
