use core::num::NonZero;
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::instances::{Change, Instance, Status};

// --- [VALUES] --------------------------------------------------------------------------

pub const DEFAULT_CPUS: Option<NonZero<u16>> = NonZero::new(4);

pub const DEFAULT_MEMORY: Option<NonZero<u64>> = NonZero::new(4 << 30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Image {
    pub arch: Architecture,
    pub location: String,
    pub digest: String,
}

impl Image {
    #[must_use]
    pub fn debian_13() -> Vec<Self> {
        const RELEASE: &str = "20261217-2695";
        let builds = [
            (Architecture::X86_64, "amd64", "95353a3ba8480eb3560ccbb6cff82738d9d0fb066cc30fff9ce8d6978468f8cb82d5b935b8f150d3f481f33dba62be6b2236e7a79111e33569762269867a2e42"),
            (Architecture::Aarch64, "arm64", "d9edec26f04bb196caa6d49e351be5b2b1e34db01cfb954b4a70da605b4c64e2128b7520c8ca25e226da2c504ca56c35df186c3ee62368aa62b5a615c283135c"),
        ];
        let location = |build: &str| format!("https://cloud.debian.org/images/cloud/trixie/{RELEASE}/debian-13-genericcloud-{build}-{RELEASE}.qcow2");
        builds.map(|(arch, build, digest)| Self { arch, location: location(build), digest: format!("sha512:{digest}") }).into()
    }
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
    pub images: Vec<Image>,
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
            ("images", json!(self.images)),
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
    pub fn change(&self, instance: Option<&Instance>) -> Change {
        instance.map_or(Change::Create, |Instance { status, template }| {
            let mut settings = self.template();
            settings.retain(|key, value| (key != "images" || *status == Status::Uninitialized) && template.get(key).unwrap_or(&Value::Null) != value);
            match (status, settings.is_empty()) {
                (Status::Running, true) => Change::Unchanged,
                (Status::Running | Status::Degraded | Status::Outdated, _) => Change::Restart(settings),
                (Status::Uninitialized | Status::Stopped, true) => Change::Start,
                (Status::Uninitialized | Status::Stopped, false) => Change::Edit(settings),
            }
        })
    }
}
