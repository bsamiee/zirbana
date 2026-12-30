use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use backon::{ConstantBuilder, Retryable};
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::SOCKET;
use crate::commands::shell;
use crate::errors::MachineError;
use crate::files::Content;
use crate::machine::{Machine, Privilege};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DAEMONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Configuration {
    System,
    Rootless { socket: PathBuf },
    Desktop { socket: PathBuf },
}

impl Configuration {
    const fn privilege(&self) -> Privilege {
        match self {
            Self::System => Privilege::Root,
            Self::Rootless { .. } | Self::Desktop { .. } => Privilege::User,
        }
    }

    fn socket(&self) -> String {
        match self {
            Self::System => SOCKET.to_owned(),
            Self::Rootless { socket } | Self::Desktop { socket } => format!("unix://{}", socket.display()),
        }
    }

    async fn folder(&self, machine: &Machine) -> Result<PathBuf, MachineError> {
        match self {
            Self::System => Ok(PathBuf::from("/etc/docker")),
            Self::Rootless { .. } => {
                let folder = machine.exec(shell(r#"printf '%s' "${XDG_CONFIG_HOME:-$HOME/.config}""#)).await?;
                Ok(PathBuf::from(OsString::from_vec(folder)).join("docker"))
            }
            Self::Desktop { .. } => Ok(machine.home().await?.join(".docker")),
        }
    }

    const fn reload(&self) -> &'static str {
        match self {
            Self::System =>
                "
                test ! -d /run/systemd/system || exec systemctl reload docker.service
                exec rc-service docker reload",
            Self::Rootless { .. } => "exec systemctl --user reload docker.service",
            Self::Desktop { .. } => "exec docker desktop restart",
        }
    }
}

// --- [REGISTRIES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registries {
    pub http: BTreeSet<String>,
    pub authorities: BTreeMap<String, String>,
}

impl Registries {
    pub fn hosts(&self) -> impl Iterator<Item = &String> { self.http.iter().chain(self.authorities.keys()) }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.http.is_empty() && self.authorities.is_empty() }

    #[must_use]
    pub const fn restarts(&self, configuration: &Configuration) -> bool {
        match configuration {
            Configuration::System | Configuration::Rootless { .. } => false,
            Configuration::Desktop { .. } => !self.is_empty(),
        }
    }

    pub async fn missing(&self, machine: &Machine, configuration: &Configuration) -> Result<Self, MachineError> {
        if self.is_empty() {
            return Ok(Self::default());
        }
        let folder = configuration.folder(machine).await?;
        let command = ["docker", "--host", &configuration.socket(), "info", "--format", "{{json .RegistryConfig}}"];
        let connections = machine.decode::<Connections>("registries of Docker", &machine.exec(command).await?)?;
        let encrypted = self.http.iter().filter(|host| connections.is_encrypted(host)).collect::<Vec<_>>();
        let paths = encrypted.iter().copied().chain(self.authorities.keys()).flat_map(|host| [certificate(&folder, host), hosts_file(&folder, host)]).collect::<Vec<_>>();
        let files = machine.contents::<Vec<u8>>(paths.iter().map(PathBuf::as_path)).await?;
        let is_decided = |host: &String| files.contains_key(&hosts_file(&folder, host));
        let is_trusted = |host: &String, authority: &String| files.get(&certificate(&folder, host)).is_some_and(|trusted| trusted == authority.as_bytes());
        Ok(Self {
            http: encrypted.into_iter().filter(|host| !is_decided(host)).cloned().collect(),
            authorities: self.authorities.iter().filter(|(host, authority)| !is_decided(host) && !is_trusted(host, authority)).map(|(host, authority)| (host.clone(), authority.clone())).collect(),
        })
    }

    pub async fn allow(&self, machine: &Machine, configuration: &Configuration) -> Result<(), MachineError> {
        const TAKEN_UP: ConstantBuilder = ConstantBuilder::new().with_delay(Duration::from_millis(500)).with_max_times(20);
        let (folder, owner) = (configuration.folder(machine).await?, machine.with_privilege(configuration.privilege()));
        let missing = self.missing(&owner, configuration).await?;
        let certificates = missing.authorities.iter().map(|(host, authority)| (certificate(&folder, host), Content::file(authority.as_bytes(), 0o644)));
        let settings = match &missing.http {
            hosts if hosts.is_empty() => None,
            hosts => {
                let path = folder.join("daemon.json");
                let written = owner.read(&path).await?.filter(|text| !text.trim_ascii().is_empty());
                let settings = written.map(|text| machine.decode::<Settings>(&format!("`{}`", path.display()), &text)).transpose()?.unwrap_or_default();
                let settings = serde_json::to_vec_pretty(&settings.with(hosts)).map_err(|source| machine.failed("state the registries of Docker", Some(source.into())))?;
                Some((path, Content::file(settings, 0o600)))
            }
        };
        let needs_reload = settings.is_some() || missing.restarts(configuration);
        let taking_up = async {
            if !needs_reload {
                return Ok(());
            }
            owner.exec(shell(configuration.reload())).await?;
            let confirm = async || match self.missing(&owner, configuration).await?.http {
                refused if refused.is_empty() => Ok(()),
                refused => Err(machine.failed(
                    format!("reach {} over HTTP, as Docker did not take up its `daemon.json`. Look for `--insecure-registry` among the flags of its service", refused.iter().format(", ")),
                    None,
                )),
            };
            confirm.retry(TAKEN_UP).when(|failure| matches!(failure, MachineError::Failed { .. } | MachineError::Command { .. })).await
        };
        owner.configure(certificates.chain(settings), taking_up).await.map(drop)
    }
}

#[derive(Deserialize)]
struct Connections {
    #[serde(rename = "IndexConfigs")]
    registries: BTreeMap<String, Registry>,
    #[serde(rename = "InsecureRegistryCIDRs")]
    networks: Option<Vec<IpNet>>,
}

impl Connections {
    fn is_encrypted(&self, host: &str) -> bool {
        let name = host.rsplit_once(':').filter(|(_, port)| port.parse::<u16>().is_ok()).map_or(host, |(name, _)| name).trim_start_matches('[').trim_end_matches(']');
        let address = if name == "localhost" { Ok(IpAddr::from(Ipv4Addr::LOCALHOST)) } else { name.parse() };
        let is_covered = |network: &IpNet| address.as_ref().is_ok_and(|address| network.contains(address));
        self.registries.get(host).map_or_else(|| !self.networks.iter().flatten().any(is_covered), |registry| registry.secure)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Registry {
    secure: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Settings {
    #[serde(rename = "insecure-registries")]
    http: Option<BTreeSet<String>>,
    #[serde(flatten)]
    others: Map<String, Value>,
}

impl Settings {
    fn with(self, http: &BTreeSet<String>) -> Self {
        const LOOPBACK: [&str; 2] = ["127.0.0.0/8", "::1/128"];
        let stated = self.http.unwrap_or_else(|| LOOPBACK.map(str::to_owned).into());
        Self { http: Some(iter::chain(stated, http.iter().cloned()).collect()), ..self }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn certificate(folder: &Path, host: &str) -> PathBuf { folder.join("certs.d").join(host).join("ca.crt") }

fn hosts_file(folder: &Path, host: &str) -> PathBuf { folder.join("certs.d").join(host).join("hosts.toml") }
