use core::fmt::Display;
use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use bytesize::ByteSize;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use zirbana_filesystem::Download;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Allocation {
    pub cpus: NonZero<u16>,
    #[serde(deserialize_with = "bytes")]
    pub memory: NonZero<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Driver {
    Krunkit,
    Qemu,
    Vz,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

// --- [SETTINGS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Containerd {
    pub system: bool,
    pub user: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mount {
    pub location: String,
    #[serde(rename = "mountPoint")]
    pub guest_path: Option<String>,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum PortForward {
    Port {
        guest_port: NonZero<u16>,
        #[serde(rename = "hostIP")]
        host_ip: IpAddr,
        host_port: NonZero<u16>,
    },
    Socket {
        guest_socket: String,
        host_socket: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum Provision {
    Boot { script: String },
    Dependency { script: String },
    System { script: String },
    User { script: String },
    Data { path: String, content: String, overwrite: bool, owner: Option<String>, permissions: Option<String> },
    Yq { path: String, expression: String, format: Option<String>, owner: Option<String>, permissions: Option<String> },
}

// --- [TEMPLATES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Template {
    pub base: Vec<String>,
    pub vm_type: Option<Driver>,
    pub cpus: Option<NonZero<u16>>,
    pub memory: Option<NonZero<u64>>,
    pub disk: Option<NonZero<u64>>,
    pub additional_disks: Vec<String>,
    pub mounts: Vec<Mount>,
    pub containerd: Option<Containerd>,
    pub param: BTreeMap<String, String>,
    pub provision: Vec<Provision>,
    pub hosts: BTreeMap<String, String>,
    pub port_forwards: Vec<PortForward>,
    pub settings: Map<String, Value>,
}

impl Template {
    #[must_use]
    pub fn docker(base: &str, release: impl Display, installer: &Download<'_>, socket: &str) -> Self {
        const INSTALL: &str = r#"#!/bin/sh
set -eu
case "$(dpkg-query -W -f '${db:Status-Status} ${Version}' docker-ce 2>/dev/null)" in "installed 5:$PARAM_release-"*) exit 0 ;; esac
DEBIAN_FRONTEND=noninteractive dpkg --configure -a
script=$(mktemp)
curl --fail --silent --show-error --location --retry 5 --output "$script" "$PARAM_installer"
printf '%s  %s\n' "$PARAM_sha256" "$script" | sha256sum --check --quiet
exec sh "$script" --version "$PARAM_release"
"#;
        let param = [("release", release.to_string()), ("installer", installer.url.to_owned()), ("sha256", hex::encode(installer.sha256))];
        let socket_user = Provision::Yq {
            path: "/etc/systemd/system/docker.socket.d/override.conf".to_owned(),
            expression: ".Socket.SocketUser=\"{{.User}}\"".to_owned(),
            format: Some("ini".to_owned()),
            owner: None,
            permissions: None,
        };
        Self {
            base: vec![base.to_owned()],
            containerd: Some(Containerd { system: false, user: false }),
            param: param.map(|(name, value)| (name.to_owned(), value)).into(),
            provision: vec![socket_user, Provision::System { script: INSTALL.to_owned() }],
            hosts: [("host.docker.internal".to_owned(), "host.lima.internal".to_owned())].into(),
            port_forwards: vec![PortForward::Socket { guest_socket: "/var/run/docker.sock".to_owned(), host_socket: format!("{{{{.Dir}}}}/{socket}") }],
            ..Self::default()
        }
    }

    pub(crate) fn settings(&self, inherited: Option<&Path>) -> (Map<String, Value>, Map<String, Value>) {
        let locators = iter::chain(inherited.map(|file| file.display().to_string()), self.base.iter().cloned()).collect::<Vec<_>>();
        let settings = [
            ("vmType", json!(self.vm_type)),
            ("cpus", json!(self.cpus)),
            ("memory", json!(self.memory.map(size))),
            ("additionalDisks", json!(self.additional_disks)),
            ("mounts", json!(self.mounts)),
            ("containerd", json!(self.containerd)),
            ("param", json!(self.param)),
            ("provision", json!(self.provision)),
            ("hostResolver", json!({ "hosts": self.hosts })),
            ("portForwards", json!(self.port_forwards)),
        ];
        let base = (!locators.is_empty()).then(|| ("base", json!(locators)));
        let disk = self.disk.map(|bytes| ("disk", json!(size(bytes))));
        let settings = settings.into_iter().chain(base).chain(disk).map(|(key, value)| (key.to_owned(), value)).chain(self.settings.clone()).collect::<Map<_, _>>();
        settings.into_iter().partition(|(_, value)| value.is_null())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn whole_mebibytes(bytes: NonZero<u64>) -> u64 {
    const MEBIBYTE: u64 = 1 << 20;
    bytes.get().div_ceil(MEBIBYTE).saturating_mul(MEBIBYTE)
}

fn size(bytes: NonZero<u64>) -> String { whole_mebibytes(bytes).to_string() }

fn bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NonZero<u64>, D::Error> {
    let ByteSize(bytes) = String::deserialize(deserializer)?.parse::<ByteSize>().map_err(D::Error::custom)?;
    NonZero::new(bytes).ok_or_else(|| D::Error::custom("expected more than zero bytes"))
}
