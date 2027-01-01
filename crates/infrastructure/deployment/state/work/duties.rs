use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::backups::{BackupSchedule, Backups, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::quantities::{Duration, Interval};
use zirbana::reference::Address;
use zirbana::telemetry::{Collection, Scrape, Telemetry};
use zirbana_backup::Subject;
use zirbana_state::records::Fingerprint;

use super::{Rewrite, stored};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DUTIES]

#[stored]
pub struct Duty {
    pub release: String,
    pub platform: Option<String> = None,
    pub assignment: Assignment,
}

#[stored]
pub enum Assignment {
    Relay(BTreeSet<Address>),
    Archive(ArchiveSchedule),
    Prune(StoreRetention),
    Supervise(String),
    Monitor(Box<MonitorSettings>),
}

impl Assignment {
    pub(crate) const fn duty(&self) -> HostDuty {
        match self {
            Self::Relay(_) => HostDuty::OutboxRelay,
            Self::Archive(schedule) => schedule.folder.duty(),
            Self::Prune(_) => HostDuty::BackupPrune,
            Self::Supervise(_) => HostDuty::Supervisor,
            Self::Monitor(_) => HostDuty::Monitor,
        }
    }
}

#[stored]
pub struct MonitorSettings {
    pub collecting: Option<CollectionSettings> = None,
    pub alerting: Option<Fingerprint> = None,
}

#[stored]
pub struct CollectionSettings {
    pub collection: Collection,
    pub telemetry: Option<Telemetry> = None,
    pub credentials: Option<Fingerprint> = None,
    pub prometheus: Vec<Scrape> = Vec::new(),
}

// --- [ARCHIVES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, derive_more::Display, VariantArray)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum ArchiveFolder {
    Backups,
    Continuous,
    Sanitized,
}

impl ArchiveFolder {
    pub(crate) fn schedules(policy: &Backups) -> impl Iterator<Item = (Self, BackupSchedule)> + Clone { Self::VARIANTS.iter().filter_map(move |&folder| Some((folder, folder.schedule(policy)?))) }

    pub(crate) const fn duty(self) -> HostDuty {
        match self {
            Self::Backups => HostDuty::Backup,
            Self::Continuous => HostDuty::BaseBackup,
            Self::Sanitized => HostDuty::BackupSanitized,
        }
    }

    pub(crate) fn schedule(self, policy: &Backups) -> Option<BackupSchedule> {
        match self {
            Self::Backups => policy.schedule,
            Self::Continuous => policy.continuous.map(|Continuous { base_backups, keep, .. }| BackupSchedule { every: base_backups.every, keep: keep.into(), .. }),
            Self::Sanitized => policy.sanitized,
        }
    }

    pub(crate) fn lock(self, policy: &Backups) -> Option<Duration> { policy.lock.filter(|_| self == Self::Backups) }
}

#[stored]
pub struct ArchiveStore {
    pub name: String,
    pub settings: Fingerprint,
    pub credentials: Fingerprint,
}

#[stored]
pub struct ArchiveSchedule {
    pub folder: ArchiveFolder,
    pub sources: BTreeMap<String, Option<Fingerprint>>,
    pub continuous: Option<Continuous> = None,
    pub every: Interval,
    pub within: Duration,
    pub lock: Option<Duration> = None,
    pub store: ArchiveStore,
}

// --- [RETENTION]

#[stored]
pub struct StoreRetention<Access = ArchiveStore> {
    pub policies: Vec<RetentionPolicy<Access>>,
    pub protected: ProtectedArchives,
}

impl StoreRetention {
    pub(crate) fn tightens(&self, prior: &Self) -> bool {
        self.policies.iter().any(|RetentionPolicy { store, folder, schedule, .. }| {
            let (same, others): (Vec<_>, Vec<_>) = prior.policies.iter().partition(|prior| prior.store.settings == store.settings);
            let mut prior = if same.is_empty() { others } else { same }.into_iter();
            prior.find(|prior| prior.folder == *folder).is_none_or(|prior| schedule.keep < prior.schedule.keep)
        })
    }
}

#[stored]
pub struct RetentionPolicy<Access = ArchiveStore> {
    pub store: Access,
    pub folder: ArchiveFolder,
    pub schedule: BackupSchedule,
    pub declared: Option<BTreeSet<Subject>>,
}

#[stored(Default)]
pub struct ProtectedArchives {
    pub services: BTreeSet<String> = BTreeSet::new(),
    pub subjects: BTreeSet<Subject> = BTreeSet::new(),
}

impl ProtectedArchives {
    pub(crate) fn contains(&self, subject: &Subject) -> bool { self.services.contains(&subject.service) || self.subjects.contains(subject) }
}
