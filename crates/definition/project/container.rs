use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::process::Lifecycle;
use crate::app::source::referenced;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::ContainerVariable;
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Standalone Docker container with its own lifetime. Docker restarts it after every exit and at boot.", rename = "Container", bound = "K: JsonSchema + Default", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, O: Default, I: Deserialize<'de>", serialize = "K: Serialize, O: Serialize, I: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Lifecycle, O = (), I = ImageReference> {
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.", with = "String")]
    pub image: I,
    #[schemars(description = "Command arguments replacing the image's default command. The image entry point still runs.", with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Environment variables passed to the container.")]
    #[serde(default)]
    pub env: BTreeMap<ContainerVariable, String> = BTreeMap::new(),
    #[schemars(description = "Container removal policy. Defaults to `stable`.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "Readiness and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Listening port used by routes and readiness.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Rotation policy for Docker's `json-file` logging driver.")]
    #[serde(default)]
    pub logs: Logs = Logs { .. },
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "is_undeclared")]
    #[schemars(skip)]
    pub on: O,
}

impl Container {
    #[must_use]
    pub fn new(id: Id<{ Kind::Container }>, image: ImageReference) -> Self { Self { id, image, keep: Lifecycle::default(), on: (), .. } }

    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        let reason = self.keep.ready.as_ref()?.unanswered(self.port)?;
        Some(at.keys(&["keep", "ready"]).refuse(format!("`{}` {reason}", self.id)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, DeserializeFromStr, SerializeDisplay, derive_more::AsRef, derive_more::Display)]
pub struct ImageReference(Reference);

impl FromStr for ImageReference {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { referenced(text).map(|(reference, _)| Self(reference)) }
}

#[record]
#[schemars(description = "Docker volume for the data of a service instance. It outlives the containers using it. Declared volumes are unavailable.", transform = builder(&["id"]))]
pub struct Volume {
    pub id: Id<{ Kind::Volume }>,
    #[schemars(description = "Machine holding the volume. Omit to use the machine of the service instance that keeps its data there.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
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

#[record(Default, Copy)]
#[schemars(description = "Log file limits for a Docker container or a launchd job.")]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the `json-file` option it sets, `max-size` and `max-file`")]
pub struct Logs {
    #[schemars(description = "Log size before rotation. Defaults to 50 MB.")]
    pub max_size: Size = Size(NonZero::new(50_000_000).unwrap()),
    #[schemars(description = "Maximum number of files including the active log. By default only the active log remains.")]
    pub max_files: NonZero<u32> = NonZero::<u32>::MIN,
}

pub(crate) const fn is_undeclared<O>(_: &O) -> bool { size_of::<O>() == 0 }
