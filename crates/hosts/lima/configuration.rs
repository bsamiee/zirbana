use core::fmt::Display;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use bytesize::ByteSize;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zirbana_filesystem::Download;

use crate::instances::{Change, Instance, Lima, LimaError, Status, decode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allocation {
    pub cpus: NonZero<u16>,
    pub memory: NonZero<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum Provision {
    Data { path: String, content: String, permissions: String },
    System { script: String },
    Yq { path: String, format: String, expression: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SocketForward {
    #[serde(rename = "guestSocket")]
    pub guest: String,
    #[serde(rename = "hostSocket")]
    pub host: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Configuration {
    pub base: Vec<String>,
    pub cpus: Option<NonZero<u16>>,
    pub memory: Option<NonZero<u64>>,
    pub disk: Option<NonZero<u64>>,
    pub parameters: BTreeMap<String, String>,
    pub provision: Vec<Provision>,
    pub hosts: BTreeMap<String, String>,
    pub forwards: Vec<SocketForward>,
}

impl Configuration {
    #[must_use]
    pub fn template(&self) -> Map<String, Value> {
        const MEBIBYTE: u128 = 1 << 20;
        let size = |bytes: NonZero<u64>| Value::String((u128::from(bytes.get()).div_ceil(MEBIBYTE) * MEBIBYTE).to_string());
        let settings = [
            ("vmType", "vz".into()),
            ("base", json!(self.base)),
            ("containerd", json!({ "system": false, "user": false })),
            ("param", json!(self.parameters)),
            ("provision", json!(self.provision)),
            ("hostResolver", json!({ "hosts": self.hosts })),
            ("portForwards", json!(self.forwards)),
            ("cpus", json!(self.cpus)),
            ("memory", self.memory.map(size).into()),
        ];
        settings.into_iter().chain(self.disk.map(|bytes| ("disk", size(bytes)))).map(|(key, value)| (key.to_owned(), value)).collect()
    }

    #[must_use]
    pub fn docker(release: impl Display, installer: &Download<'_>, socket: &str) -> Self {
        const INSTALL: &str = r#"#!/bin/sh
set -eu
case "$(dpkg-query -W -f '${db:Status-Status} ${Version}' docker-ce 2>/dev/null)" in "installed 5:$PARAM_release-"*) exit 0 ;; esac
DEBIAN_FRONTEND=noninteractive dpkg --configure -a
script=$(mktemp)
curl --fail --silent --show-error --location --retry 5 --output "$script" "$PARAM_installer"
printf '%s  %s\n' "$PARAM_sha256" "$script" | sha256sum --check --quiet
exec sh "$script" --version "$PARAM_release"
"#;
        let parameters = [("release", release.to_string()), ("installer", installer.url.to_owned()), ("sha256", hex::encode(installer.sha256))];
        let owner = Provision::Yq { path: "/etc/systemd/system/docker.socket.d/override.conf".to_owned(), format: "ini".to_owned(), expression: ".Socket.SocketUser=\"{{.User}}\"".to_owned() };
        Self {
            base: vec!["template:_images/debian-13".to_owned()],
            parameters: parameters.map(|(name, value)| (name.to_owned(), value)).into(),
            provision: vec![owner, Provision::System { script: INSTALL.to_owned() }],
            hosts: [("host.docker.internal".to_owned(), "host.lima.internal".to_owned())].into(),
            forwards: vec![SocketForward { guest: "/var/run/docker.sock".to_owned(), host: format!("{{{{.Dir}}}}/{socket}") }],
            ..Self::default()
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance {
    #[must_use]
    pub fn change(&self, mut template: Map<String, Value>) -> Change {
        template.retain(|key, value| (key != "images" || self.status == Status::Stopped) && self.template.get(key).unwrap_or(&Value::Null) != value);
        match (self.status, template.is_empty()) {
            (Status::Running, true) => Change::Unchanged,
            (Status::Running | Status::Degraded | Status::Outdated, _) => Change::Restart(template),
            (Status::Stopped, true) => Change::Start,
            (Status::Stopped, false) => Change::Edit(template),
        }
    }
}

impl Lima {
    pub async fn change(&self, configuration: &Configuration, instance: Option<&Instance>) -> Result<Change, LimaError> {
        let template = configuration.template();
        let Some(instance) = instance else { return Ok(Change::Create(template)) };
        let resolved = self.run(&["template", "copy", "--embed-all", "-", "-"], &serde_json::to_vec(&template).map_err(io::Error::from)?).await?;
        Ok(instance.change(serde_saphyr::from_slice(&resolved).map_err(io::Error::other)?))
    }

    pub async fn defaults(&self) -> Result<Allocation, LimaError> {
        #[derive(Deserialize)]
        struct Information {
            #[serde(rename = "defaultTemplate")]
            template: Template,
        }
        #[derive(Deserialize)]
        struct Template {
            cpus: NonZero<u16>,
            memory: String,
        }
        let printed = self.run(&["info"], &[]).await?;
        let Information { template: Template { cpus, memory } } = decode(&printed)?;
        let bytes = memory.parse::<ByteSize>().map_err(io::Error::other)?.as_u64();
        Ok(Allocation { cpus, memory: NonZero::new(bytes).ok_or(ErrorKind::InvalidData).map_err(io::Error::from)? })
    }
}
