use core::ops::RangeInclusive;
use core::str::FromStr;
use core::time::Duration;
use std::borrow::Cow;
use std::path::Path;

use itertools::Itertools;
use zirbana_filesystem::Download;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Platform;
use zirbana_machine::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
#[display("v{major}.{minor}.{patch}+k3s{revision}")]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub revision: u16,
}

impl Version {
    pub const OLDEST: Self = Self { major: 1, minor: 33, patch: 1, revision: 1 };

    const fn is_within(self, minors: u16, other: Self) -> bool { self.major == other.major && self.minor.abs_diff(other.minor) <= minors }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no K3s release such as `v1.37.4+k3s1`")]
pub struct InvalidVersion(pub String);

impl FromStr for Version {
    type Err = InvalidVersion;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let read = || {
            let [major, minor, patch, revision] = text.strip_prefix('v')?.replace("+k3s", ".").split('.').map(|number| number.parse().ok()).collect_array()?;
            Some(Self { major: major?, minor: minor?, patch: patch?, revision: revision? }).filter(|version| version.to_string() == text)
        };
        read().ok_or_else(|| InvalidVersion(text.to_owned()))
    }
}

// --- [STEPS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skew {
    pub servers: RangeInclusive<Version>,
    pub agents: Option<RangeInclusive<Version>>,
}

impl Skew {
    const SERVERS: u16 = 1;
    const AGENTS: u16 = 3;

    pub fn new(servers: impl IntoIterator<Item = Version>, agents: impl IntoIterator<Item = Version>) -> Option<Self> { Some(Self { servers: range(servers)?, agents: range(agents) }) }

    pub fn server(&self, from: Option<Version>, to: Version) -> Result<(), UnsupportedStep> {
        let (oldest, newest) = (*self.servers.start(), *self.servers.end());
        match (from, &self.agents) {
            (Some(from), _) if to < from => Err(UnsupportedStep::Downgrade { from, to }),
            _ if to > oldest && !to.is_within(Self::SERVERS, oldest) => Err(UnsupportedStep::SkipsMinor { from: oldest, to }),
            _ if to < newest && !to.is_within(Self::SERVERS, newest) => Err(UnsupportedStep::BehindServers { server: newest, to }),
            (_, Some(agents)) if agents.end().minor > to.minor => Err(UnsupportedStep::AheadOfServers { server: to, to: *agents.end() }),
            (_, Some(agents)) if !to.is_within(Self::AGENTS, *agents.start()) => Err(UnsupportedStep::LeavesAgents { agent: *agents.start(), to }),
            _ => Ok(()),
        }
    }

    pub fn agent(&self, to: Version) -> Result<(), UnsupportedStep> {
        let (oldest, newest) = (*self.servers.start(), *self.servers.end());
        (to <= oldest).ok_or(UnsupportedStep::AheadOfServers { server: oldest, to })?;
        to.is_within(Self::AGENTS, newest).ok_or(UnsupportedStep::BehindServers { server: newest, to })
    }
}

fn range(versions: impl IntoIterator<Item = Version>) -> Option<RangeInclusive<Version>> { versions.into_iter().minmax().into_option().map(|(oldest, newest)| oldest..=newest) }

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnsupportedStep {
    #[error("a server of K3s {from} cannot go back to {to}, as its database may have changed. Restore a snapshot that {to} took instead")]
    Downgrade { from: Version, to: Version },
    #[error("K3s {from} cannot become {to} in one step. Go through the newest release of v{}.{}", from.major, from.minor.saturating_add(Skew::SERVERS))]
    SkipsMinor { from: Version, to: Version },
    #[error("agents of K3s {agent} are too old for a server of {to}, so they are upgraded first")]
    LeavesAgents { agent: Version, to: Version },
    #[error("an agent of K3s {to} is newer than a server of {server}")]
    AheadOfServers { server: Version, to: Version },
    #[error("K3s {to} is too old beside a server of {server}")]
    BehindServers { server: Version, to: Version },
}

// --- [RELEASES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub downloads: Cow<'static, str> = Cow::Borrowed("https://github.com/k3s-io/k3s/releases/download"),
}

impl Release {
    pub(crate) async fn install(&self, machine: &Machine, platform: &Platform, path: &Path, within: Duration) -> Result<(), MachineError> {
        const INSTALLED: &str = r#""$1" --version 2>/dev/null || :"#;
        let printed = machine.exec(shell(INSTALLED).args([path])).await?;
        let installed = String::from_utf8_lossy(&printed).split_ascii_whitespace().nth(2).and_then(|version| version.parse::<Version>().ok());
        match installed {
            Some(version) if version == self.version => Ok(()),
            Some(_) | None => self.download(machine, platform, path, within).await,
        }
    }

    async fn download(&self, machine: &Machine, platform: &Platform, path: &Path, within: Duration) -> Result<(), MachineError> {
        let folder = format!("{}/{}", self.downloads, self.version.to_string().replace('+', "%2B"));
        let list = format!("{folder}/sha256sum-{}.txt", platform.architecture);
        machine.ensure_program("curl", "curl", within).await?;
        let checksums = machine.exec(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3", &list]).await?;
        let binary = String::from_utf8_lossy(&checksums).lines().find_map(|line| {
            let (digest, name) = line.split_once("  ").filter(|(_, name)| Path::new(name).extension().is_none())?;
            let mut sha256 = [0; 32];
            hex::decode_to_slice(digest, &mut sha256).ok().map(|()| (format!("{folder}/{name}"), sha256))
        });
        let (url, sha256) = binary.ok_or_else(|| machine.malformed(format!("checksum of K3s in `{list}`"), None))?;
        machine.install(&Download { url: &url, sha256 }, path).await
    }
}
