use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::DeserializeAs;

use crate::app::process::Supervision;
use crate::names::ContainerVariable;
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Standalone Docker container with its own lifetime and restart policy.", rename = "Container", bound = "K: JsonSchema + Default", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, O: Default, I: From<Reference>", serialize = "K: Serialize, O: Serialize, I: fmt::Display"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Supervision, O = (), I = Reference> {
    #[schemars(description = "Unique container name within its environment. The serialized ID starts with `container:`.")]
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Container image reference.", with = "String")]
    #[serde_as(deserialize_as = "Pulled", serialize_as = "serde_with::DisplayFromStr")]
    pub image: I,
    #[schemars(description = "Command arguments replacing the image's default command. The image entry point still runs.", with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Environment variables passed to the container.")]
    #[serde(default)]
    pub env: BTreeMap<ContainerVariable, String> = BTreeMap::new(),
    #[schemars(description = "Container removal policy. Defaults to `stable`.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "Startup, restart, readiness, and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Listening port used by routes and readiness probes that omit a port.")]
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

#[record]
#[schemars(description = "Docker volume that outlives the containers using it. Declared volumes are unavailable.", transform = builder(&["id"]))]
pub struct Volume {
    #[schemars(description = "Unique volume name within its environment. The serialized ID starts with `volume:`.")]
    pub id: Id<{ Kind::Volume }>,
    #[schemars(description = "Machine holding the volume. Omit to use the machine of the workload that mounts it.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(Copy, Default, strum::EnumDiscriminants)]
#[schemars(description = "When the engine removes a container.")]
#[strum_discriminants(derive(Deserialize, derive_more::Display), serde(rename_all = "lowercase"), display(rename_all = "lowercase"))]
pub enum Lifetime {
    #[schemars(description = "Remove when the container stops or the last session connection closes.")]
    Ephemeral,
    #[schemars(description = "Remove when the lifetime expires. The renewal rule can extend it.", transform = builder(&["time"]))]
    Expiring {
        #[schemars(description = "Lifetime before automatic removal.")]
        time: Duration,
        #[schemars(description = "Event that renews the container's lifetime.")]
        renew: Option<Renew>,
    },
    #[schemars(description = "Keep until explicitly removed.")]
    #[default]
    Stable,
}

#[words]
#[schemars(description = "Events that renew the lifetime of an expiring container.")]
pub enum Renew {
    #[schemars(description = "Renew on an engine operation or container traffic.")]
    Activity,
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

struct Pulled;

impl<'de, I> DeserializeAs<'de, I> for Pulled
where I: From<Reference>
{
    fn deserialize_as<D>(deserializer: D) -> Result<I, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        crate::app::source::referenced(&text).map(|(reference, _)| I::from(reference)).map_err(D::Error::custom)
    }
}
