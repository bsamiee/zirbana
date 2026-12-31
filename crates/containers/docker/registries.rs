use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError, Privilege};
use zirbana_registry::{Connection, Host};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Configuration {
    System,
    Rootless,
    Desktop,
}

impl Configuration {
    pub const fn restarts(self) -> bool { matches!(self, Self::Desktop) }

    pub async fn missing(self, machine: &Machine, registries: &BTreeMap<Host, Connection>) -> Result<BTreeSet<String>, MachineError> {
        self.outdated(machine, registries).await.map(|files| files.into_keys().map(ToString::to_string).collect())
    }

    pub async fn allow(self, machine: &Machine, registries: &BTreeMap<Host, Connection>) -> Result<(), MachineError> {
        let owner = machine.with_privilege(match self {
            Self::System => Privilege::Root,
            Self::Rootless | Self::Desktop => Privilege::User,
        });
        let outdated = self.outdated(&owner, registries).await?;
        let needs_restart = self.restarts() && !outdated.is_empty();
        let restarting = OptionFuture::from(needs_restart.then(|| owner.exec(["docker", "desktop", "restart"])));
        owner.configure(outdated.into_values().flatten(), async { restarting.await.transpose() }).await.map(drop)
    }

    async fn outdated<'host>(self, machine: &Machine, registries: &'host BTreeMap<Host, Connection>) -> Result<BTreeMap<&'host Host, Vec<(PathBuf, Content)>>, MachineError> {
        if registries.is_empty() {
            return Ok(BTreeMap::new());
        }
        let folder = match self {
            Self::System => "/etc/docker",
            Self::Rootless => "${XDG_CONFIG_HOME:-$HOME/.config}/docker",
            Self::Desktop => "$HOME/.docker",
        };
        let folder = PathBuf::from(OsString::from_vec(machine.exec(shell(&format!("printf '%s/certs.d' \"{folder}\""))).await?));
        let declared = registries.iter().map(|(host, connection)| (host, files(&folder.join(host.to_string()), host, connection))).collect::<BTreeMap<_, _>>();
        let placed = machine.contents::<Vec<u8>>(declared.values().flatten().map(|(path, _)| path)).await?;
        let is_outdated = |host: &Host, files: &[(PathBuf, Content)]| {
            let is_decided = placed.get(&folder.join(host.to_string()).join("hosts.toml")).is_some_and(|hosts| *hosts != over_http(host).as_bytes());
            !is_decided && files.iter().any(|(path, content)| placed.get(path).map(Vec::as_slice) != content.bytes())
        };
        Ok(declared.into_iter().filter(|(host, files)| is_outdated(host, files)).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn files(folder: &Path, host: &Host, connection: &Connection) -> Vec<(PathBuf, Content)> {
    let [hosts, authority] = ["hosts.toml", "ca.crt"].map(|name| folder.join(name));
    match connection {
        Connection::Http => vec![(hosts, Content::file(over_http(host), 0o644))],
        Connection::Authority(certificate) => vec![(hosts, Content::Absent), (authority, Content::file(certificate.as_str(), 0o644))],
    }
}

fn over_http(host: &Host) -> String { format!("server = \"http://{host}\"\n") }
