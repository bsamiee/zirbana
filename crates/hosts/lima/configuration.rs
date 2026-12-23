use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};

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
    pub parameters: BTreeMap<String, String>,
    pub provision: Vec<Provision>,
    pub hosts: BTreeMap<String, String>,
    pub forwards: Vec<SocketForward>,
}

impl Serialize for Configuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Template<'value> {
            vm_type: &'static str,
            images: &'value [Image],
            mount_types_unsupported: [&'static str; 1],
            containerd: BTreeMap<&'static str, bool>,
            param: &'value BTreeMap<String, String>,
            provision: &'value [Provision],
            host_resolver: BTreeMap<&'static str, &'value BTreeMap<String, String>>,
            port_forwards: &'value [SocketForward],
            #[serde(skip_serializing_if = "Option::is_none")]
            cpus: Option<NonZero<u16>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            memory: Option<String>,
        }
        Template {
            vm_type: "vz",
            images: &self.images,
            mount_types_unsupported: ["9p"],
            containerd: BTreeMap::from([("system", false), ("user", false)]),
            param: &self.parameters,
            provision: &self.provision,
            host_resolver: BTreeMap::from([("hosts", &self.hosts)]),
            port_forwards: &self.forwards,
            cpus: self.cpus,
            memory: self.memory().map(|bytes| bytes.to_string()),
        }
        .serialize(serializer)
    }
}

impl Configuration {
    pub fn change(&self, name: &str, held: Option<&Instance>) -> Result<Change, LimaError> {
        let Some(Instance { status, cpus, memory, param }) = held else { return Ok(Change::Create) };
        let running = match status {
            Status::Running => true,
            Status::Stopped | Status::Broken | Status::Uninitialized => false,
            Status::Installing => return Err(LimaError::Installing { instance: name.to_owned() }),
        };
        let sizes =
            [self.cpus.filter(|count| count.get() != *cpus).map(|count| format!(".cpus = {count}")), self.memory().filter(|bytes| bytes != memory).map(|bytes| format!(".memory = \"{bytes}\""))];
        let parameters = self
            .parameters
            .iter()
            .filter(|(key, value)| param.get(*key) != Some(value))
            .map(|(key, value)| Ok::<_, serde_json::Error>(format!(".param[{}] = {}", serde_json::to_string(key)?, serde_json::to_string(value)?)));
        let settings = sizes.into_iter().flatten().map(Ok).chain(parameters).collect::<Result<Vec<_>, _>>()?;
        Ok(match (NEVec::try_from_vec(settings), running) {
            (Some(settings), running) => Change::Edit { running, settings },
            (None, false) => Change::Start,
            (None, true) => Change::Unchanged,
        })
    }

    fn memory(&self) -> Option<u64> {
        const MEBIBYTE: u64 = 1 << 20;
        self.memory.map(|bytes| bytes.get().max(MEBIBYTE).div_euclid(MEBIBYTE) * MEBIBYTE)
    }
}
