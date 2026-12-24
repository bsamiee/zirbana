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
        location: Cow::Borrowed("https://cloud.debian.org/images/cloud/trixie/20261130-2678/debian-13-genericcloud-amd64-20261130-2678.qcow2"),
        digest: Cow::Borrowed("sha512:f5bb8e84eb2b99de53f38b2cfaad68364bdcebace3007235c367678f03b628d18b09fc20ee214c25c85a6f3e6eb4cdb68fce9978337e8939ca1f35d76ecf8407"),
    },
    Image {
        arch: Architecture::Aarch64,
        location: Cow::Borrowed("https://cloud.debian.org/images/cloud/trixie/20261130-2678/debian-13-genericcloud-arm64-20261130-2678.qcow2"),
        digest: Cow::Borrowed("sha512:8254d49dc756d25f7b0f4cf867eeef535882603734e8db258670da42e29cc58dc0c0b72792ae4be26a64aa75d9be80c608cba7e5928822f36394ea2b5ae7a050"),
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
            ("mountTypesUnsupported", json!(["9p"])),
            ("containerd", json!({ "system": false, "user": false })),
            ("param", json!(self.parameters)),
            ("provision", json!(self.provision)),
            ("hostResolver", json!({ "hosts": self.hosts })),
            ("portForwards", json!(self.forwards)),
            ("cpus", json!(self.cpus)),
            ("memory", json!(self.memory.map(whole))),
            ("disk", json!(self.disk.map(whole))),
        ];
        settings.into_iter().filter(|(_, value)| !value.is_null()).map(|(key, value)| (key.to_owned(), value)).collect()
    }

    pub fn change(&self, name: &str, held: Option<&Instance>) -> Result<Change, LimaError> {
        let Some(Instance { status, errors, template }) = held else { return Ok(Change::Create) };
        let running = match status {
            Status::Running => true,
            Status::Stopped | Status::Uninitialized => false,
            Status::Broken => return Err(LimaError::Broken { instance: name.to_owned(), errors: errors.clone() }),
            Status::Installing => return Err(LimaError::Installing { instance: name.to_owned() }),
        };
        let settings = self.template().into_iter().filter(|(key, value)| key != "images" && template.get(key) != Some(value)).collect::<Map<_, _>>();
        Ok(match (settings.is_empty(), running) {
            (false, running) => Change::Edit { running, settings },
            (true, false) => Change::Start,
            (true, true) => Change::Unchanged,
        })
    }
}
