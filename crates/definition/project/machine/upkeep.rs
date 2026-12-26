use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana_jobs::Cron;

use crate::names::text;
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Contents and POSIX mode of a host file. Keep secrets in secret sources.")]
pub struct HostFile {
    pub content: String,
    #[schemars(range(max = 511), description = "POSIX permission bits as a whole number. Defaults to 420 (0644).")]
    #[serde(default = "HostFile::default_mode")]
    pub mode: u16 = Self::default_mode(),
}

impl HostFile {
    const fn default_mode() -> u16 { 0o644 }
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

text! {
    Package(named "a native package name, beginning with an ASCII letter or digit", "[a-zA-Z0-9][a-zA-Z0-9._+-]*");
    FilePath(named "an absolute file path without empty components, dot components or NUL")
        where |text: &str| !text.contains('\0') && text.strip_prefix('/').is_some_and(|path| path.split('/').all(|part| !matches!(part, "" | "." | "..")));
    KernelSetting(named "a kernel setting such as `vm.swappiness` or `net/ipv4/ip_forward`", "[a-zA-Z0-9_][a-zA-Z0-9_./-]*")
        where |key: &str| key.split('/').all(|part| !matches!(part, "" | "." | ".."));
    KernelValue(named "a kernel setting's single-line value", r"[^\x00-\x1f]+");
}
