use core::{num::NonZero, str::FromStr};
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_service_manager::supervision::Logs;

use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{ContainerVariable, Name};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Id, Kind, Origin, ResourceOptions, Segment};
use crate::schema::{builder, record};
use crate::values::ProgramValue;
use crate::volume::MountPath;
use crate::{app::process::Lifecycle, app::source::parse_image_reference, decoding::variables};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.", rename = "Container")]
#[schemars(bound = "K: JsonSchema + Default", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, O: Default, I: Deserialize<'de>", serialize = "K: Serialize, O: Serialize, I: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Lifecycle, O = (), I = ImageReference> {
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.", with = "String")]
    pub image: I,
    #[schemars(description = "Command arguments replacing the image's default command. The image entry point still runs.", with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Memory requested and limited for this container. Omit for no limit.")]
    #[serde(default)]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited for this container. Omit for no limit.")]
    #[serde(default)]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "Named volumes by absolute path in the container.")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>> = BTreeMap::new(),
    #[schemars(description = "Environment variables passed to the container.")]
    #[serde(default, deserialize_with = "variables")]
    pub env: BTreeMap<ContainerVariable, ProgramValue> = BTreeMap::new(),
    #[schemars(description = "Container removal policy. Defaults to `stable`.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "Run continuously or create a fresh container on request.")]
    #[serde(default)]
    pub run: Run = Run::Continuous,
    #[schemars(description = "Time an on-demand container may run before it is stopped.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Readiness and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Refuse a routed replacement that would have to stop the running container before its successor is ready.")]
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub keep_running: bool = false,
    #[schemars(description = "Listening port used by routes and readiness.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Rotation policy for Docker's `json-file` logging driver.")]
    #[serde(default)]
    pub logs: Logs<Size>,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "is_undeclared")]
    #[schemars(skip)]
    pub on: O,
}

impl<K, O, I> Container<K, O, I> {
    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let former = self.options.aliases.iter().filter_map(|alias| match alias.segments() {
            [Segment::Container(name)] => Some(name),
            _ => None,
        });
        core::iter::chain([self.id.name()], former)
    }
}

impl Container {
    #[must_use]
    pub fn new(id: Id<{ Kind::Container }>, image: ImageReference) -> Self { Self { id, image, keep: Lifecycle::default(), logs: Logs::default(), on: (), .. } }

    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let manual = self.run == Run::Manual;
        let expiry = (manual && self.lifetime != Lifetime::Stable).then(|| at.key("lifetime").refuse(format!("`{}` ends when the command exits or its timeout expires", self.id)));
        self.keep.faults(at, manual, self.port, self.timeout).chain(expiry)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, DeserializeFromStr, SerializeDisplay, derive_more::AsRef, derive_more::Display)]
pub struct ImageReference(Reference);

impl FromStr for ImageReference {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { parse_image_reference(text).map(|(reference, _)| Self(reference)) }
}

#[record(Copy, Default)]
#[schemars(description = "When the engine removes a container.")]
pub enum Lifetime {
    #[schemars(description = "Remove once the time has passed.", transform = builder(&["time"]))]
    Expiring {
        #[schemars(description = "Lifetime before automatic removal.")]
        time: Duration,
        #[schemars(description = "Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.")]
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        renew: bool = false,
    },
    #[schemars(description = "Keep until explicitly removed.")]
    #[default]
    Stable,
}

#[record(Copy, Default)]
pub enum Run {
    #[default]
    Continuous,
    Manual,
}

pub(crate) const fn is_undeclared<O>(_: &O) -> bool { size_of::<O>() == 0 }
