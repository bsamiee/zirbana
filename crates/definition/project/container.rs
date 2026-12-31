use core::{num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, FromInto, SerializeDisplay};
use zirbana_service_manager::supervision::Logs;

use crate::app::process::{Lifecycle, Trigger};
use crate::decoding::entries;
use crate::errors::InvalidValue;
use crate::file::{FileContent, FilePath, MountPath, ProgramFile};
use crate::names::ContainerVariable;
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind, ProgramReference};
use crate::registry::parse_image_reference;
use crate::schema::{builder, record};
use crate::values::Expression;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(managed)]
#[schemars(description = "Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.", rename = "Container")]
#[schemars(bound = "", transform = builder(&["id"]))]
#[serde(bound(deserialize = "O: Default, I: Deserialize<'de>", serialize = "I: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<O = (), I = ImageReference> {
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.", with = "String")]
    pub image: I,
    #[schemars(description = "Command arguments replacing the image's default command. The image entry point still runs.", with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Memory requested and limited for this container. Omit for no limit.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited for this container. Omit for no limit.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.")]
    #[schemars(with = "BTreeSet<ProgramReference>")]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub after: BTreeSet<Address> = BTreeSet::new(),
    #[schemars(description = "Named volumes by absolute path in the container.")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>> = BTreeMap::new(),
    #[schemars(description = "Environment variables passed to the container.")]
    #[serde(deserialize_with = "entries", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<ContainerVariable, Expression> = BTreeMap::new(),
    #[schemars(description = "Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.")]
    #[schemars(with = "BTreeMap<FilePath, FileContent>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<FileContent>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<FilePath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Container removal policy. Defaults to `stable`.")]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "Run continuously or create a fresh container on request.", with = "String", extend("enum" = ["continuous", "manual"]))]
    pub run: Trigger = Trigger::Continuous,
    #[schemars(description = "Time an on-demand container may run before it is stopped.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Readiness and shutdown settings.")]
    #[serde(default)]
    pub keep: Lifecycle,
    #[schemars(description = "Refuse a routed replacement that would have to stop the running container before its successor is ready.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub keep_running: bool = false,
    #[schemars(description = "Listening port used by routes and readiness.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Rotation policy for Docker's `json-file` logging driver.")]
    #[serde(default)]
    pub logs: Logs<Size>,
    #[serde(skip)]
    pub on: O,
}

impl Container {
    pub fn new(id: Id<{ Kind::Container }>, image: ImageReference) -> Self { Self { id, image, keep: Lifecycle::default(), logs: Logs::default(), on: (), .. } }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, DeserializeFromStr, SerializeDisplay, derive_more::AsRef, derive_more::Display)]
pub struct ImageReference(Reference);

crate::Rewrite! { ImageReference }

impl FromStr for ImageReference {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { parse_image_reference(text).map(|(reference, _)| Self(reference)) }
}

#[record(Copy)]
#[schemars(description = "When the engine removes a container.")]
pub enum Lifetime {
    #[schemars(description = "Remove once the time has passed.", transform = builder(&["time"]))]
    Expiring {
        #[schemars(description = "Lifetime before automatic removal.")]
        time: Duration,
        #[schemars(description = "Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.")]
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        renew: bool,
    },
    #[schemars(description = "Keep until explicitly removed.")]
    Stable,
}
