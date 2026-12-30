use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana_jobs::Cron;

use crate::decoding::object;
use crate::file::{FileMode, FilePath};
use crate::names::{PrivateText, text};
use crate::quantities::Duration;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host.")]
pub struct Upkeep {
    #[schemars(description = "Native package names to keep installed. Removing a name leaves its package installed.")]
    pub packages: BTreeSet<Package> = BTreeSet::new(),
    #[schemars(description = "Plain text files, keyed by absolute host path. Removing a path leaves its file in place.")]
    pub files: BTreeMap<FilePath, HostFile> = BTreeMap::new(),
    #[schemars(description = "Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration.")]
    pub sysctls: BTreeMap<KernelSetting, KernelValue> = BTreeMap::new(),
    #[schemars(description = "Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd.")]
    pub firewall: bool = false,
}

impl Upkeep {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.packages.is_empty() && self.files.is_empty() && self.sysctls.is_empty() && !self.firewall }
}

#[record]
#[schemars(description = "Contents and mode of a host file. Keep secrets in secret sources.")]
pub struct HostFile {
    pub content: PrivateText,
    #[schemars(description = "Permissions. Defaults to `0644`.")]
    pub mode: FileMode = FileMode::PUBLIC,
}

#[record]
#[schemars(description = "Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require.")]
pub struct Maintenance {
    #[schemars(description = "Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`.")]
    pub opens: Cron,
    #[schemars(description = "How long the window stays open. Work already dispatched finishes before another host starts.")]
    pub within: Duration,
}

impl Maintenance {
    #[must_use]
    pub fn window(&self, now: Timestamp) -> Option<(Timestamp, Timestamp)> {
        let start = self.opens.newest(now)?;
        let end = start.checked_add(*self.within.as_ref()).ok()?;
        (now < end).then_some((start, end))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, crate::Rewrite)]
#[serde(rename_all = "kebab-case", expecting = "expected `manual`, or the settings of automatic recovery")]
#[schemars(description = "What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow.")]
pub enum Recovery {
    #[schemars(description = "Report the loss and open an alert. A person decides on each act.")]
    Manual,
    #[serde(untagged, deserialize_with = "object")]
    Automatic(AutomaticRecovery),
}

impl Recovery {
    #[must_use]
    pub const fn automatic(&self) -> Option<&AutomaticRecovery> { if let Self::Automatic(recovery) = self { Some(recovery) } else { None } }
}

#[record(Default)]
#[schemars(description = "How controllers recover a lost machine.")]
pub struct AutomaticRecovery {
    #[schemars(description = "Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes.")]
    pub after: Duration = Duration::from_secs(const { NonZero::new(120).unwrap() }),
    #[schemars(description = "Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true.")]
    pub replace: bool = true,
}

text! {
    Package(named "a native package name, beginning with an ASCII letter or digit", "[a-zA-Z0-9][a-zA-Z0-9._+-]*");
    KernelSetting(named "a kernel setting such as `vm.swappiness` or `net/ipv4/ip_forward`", "[a-zA-Z0-9_][a-zA-Z0-9_./-]*")
        where |key: &str| key.split('/').all(|part| !matches!(part, "" | "." | ".."));
    KernelValue(named "a kernel setting's single-line value", r"[^\x00-\x1f]+");
}

crate::Rewrite! { Package, KernelSetting, KernelValue }
