use core::str::FromStr;
use core::time::Duration;
use std::borrow::Cow;
use std::path::Path;

use itertools::Itertools;
use zirbana_filesystem::Download;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Platform;
use zirbana_machine::{Machine, MachineError};

use crate::configuration::Role;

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

impl Version {
    pub fn supports(self, role: Role, from: Option<Self>, members: impl IntoIterator<Item = (Role, Self)>) -> Result<(), UnsupportedStep> {
        let serves = |server: Self, agent: Self| match server.minor.checked_sub(agent.minor) {
            Some(0..=3) => Ok(()),
            Some(4..) => Err(UnsupportedStep::TooOld { agent, server }),
            None => Err(UnsupportedStep::TooNew { agent, server }),
        };
        from.filter(|from| role == Role::Server && self < *from).map_or(Ok(()), |from| Err(UnsupportedStep::Downgrade { from, to: self }))?;
        members.into_iter().try_for_each(|(other, version)| match (role, other) {
            (Role::Server, Role::Server) => (self.minor.abs_diff(version.minor) <= 1).ok_or(UnsupportedStep::SkipsMinor { from: version, to: self }),
            (Role::Server, Role::Agent) => serves(self, version),
            (Role::Agent, Role::Server) => serves(version, self),
            (Role::Agent, Role::Agent) => Ok(()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnsupportedStep {
    #[error("a server of K3s {from} cannot go back to {to}, as its database may have changed. Restore a snapshot that {to} took instead")]
    Downgrade { from: Version, to: Version },
    #[error("servers of K3s {from} and {to} cannot run side by side. Go through the newest release of each minor version between them")]
    SkipsMinor { from: Version, to: Version },
    #[error("an agent of K3s {agent} is too old for a server of {server}, so it is upgraded first")]
    TooOld { agent: Version, server: Version },
    #[error("an agent of K3s {agent} is newer than a server of {server}")]
    TooNew { agent: Version, server: Version },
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
        let installed = machine.text(shell(INSTALLED).args([path])).await?.split_ascii_whitespace().nth(2).and_then(|version| version.parse::<Version>().ok());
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
