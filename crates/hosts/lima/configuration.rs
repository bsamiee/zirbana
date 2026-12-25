use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::errors::LimaError;
use crate::instances::{Change, Instance, Status};

// --- [VALUES] --------------------------------------------------------------------------

pub const DEBIAN_13: [Image; 2] = [
    Image {
        arch: Architecture::X86_64,
        location: Cow::Borrowed("https://cloud.debian.org/images/cloud/trixie/20261217-2695/debian-13-genericcloud-amd64-20261217-2695.qcow2"),
        digest: Cow::Borrowed("sha512:95353a3ba8480eb3560ccbb6cff82738d9d0fb066cc30fff9ce8d6978468f8cb82d5b935b8f150d3f481f33dba62be6b2236e7a79111e33569762269867a2e42"),
    },
    Image {
        arch: Architecture::Aarch64,
        location: Cow::Borrowed("https://cloud.debian.org/images/cloud/trixie/20261217-2695/debian-13-genericcloud-arm64-20261217-2695.qcow2"),
        digest: Cow::Borrowed("sha512:d9edec26f04bb196caa6d49e351be5b2b1e34db01cfb954b4a70da605b4c64e2128b7520c8ca25e226da2c504ca56c35df186c3ee62368aa62b5a615c283135c"),
    },
];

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
    pub location: Cow<'static, str>,
    pub digest: Cow<'static, str>,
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
        const MEBIBYTE: u64 = 1 << 20;
        let whole = |size: NonZero<u64>| (size.get().max(MEBIBYTE).div_euclid(MEBIBYTE) * MEBIBYTE).to_string();
        let settings = [
            ("vmType", json!("vz")),
            ("images", json!(self.images)),
            ("containerd", json!({ "system": false, "user": false })),
            ("param", json!(self.parameters)),
            ("provision", json!(self.provision)),
            ("hostResolver", json!({ "hosts": self.hosts })),
            ("portForwards", json!(self.forwards)),
            ("cpus", json!(self.cpus)),
            ("memory", json!(self.memory.map(whole))),
        ];
        settings.into_iter().chain(self.disk.map(|size| ("disk", json!(whole(size))))).map(|(key, value)| (key.to_owned(), value)).collect()
    }

    pub fn change(&self, name: &str, held: Option<&Instance>) -> Result<Change, LimaError> {
        let Some(Instance { status, errors, template }) = held else { return Ok(Change::Create) };
        let reports = |reasons: &[&str]| errors.iter().any(|error| reasons.iter().any(|&reason| error.contains(reason)));
        let running = match status {
            Status::Running => true,
            Status::Stopped | Status::Uninitialized => false,
            Status::Broken if reports(&["host agent is unreachable", "driver is running but host agent is not"]) => false,
            Status::Broken if !reports(&["host agent is running but driver is not"]) => return Err(LimaError::Broken { instance: name.to_owned(), errors: errors.clone() }),
            Status::Broken | Status::Installing => return Err(LimaError::Installing { instance: name.to_owned() }),
        };
        let applies = |key: &str| key != "images" || *status == Status::Uninitialized;
        let settings = self.template().into_iter().filter(|(key, value)| applies(key) && template.get(key).unwrap_or(&Value::Null) != value).collect::<Map<_, _>>();
        Ok(match (settings.is_empty(), running) {
            (false, running) => Change::Edit { running, settings },
            (true, false) => Change::Start,
            (true, true) => Change::Unchanged,
        })
    }
}
