use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

use crate::app::process::Supervision;
use crate::decoding::Text;
use crate::names::ContainerVariable;
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A Docker container for any purpose, with a lifetime.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, O: Default, I: From<Reference>", serialize = "K: Serialize, I: fmt::Display"))]
#[schemars(rename = "Container", bound = "K: JsonSchema + Default")]
#[schemars(transform = Annotation::Builder { name: "container", module: "zirbana", positional: vec!["id"] })]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Supervision, O = (), I = Reference> {
    #[schemars(description = "Identity of this container: `container:` and the name its writer chose.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Image it runs.")]
    #[schemars(with = "String")]
    #[serde_as(deserialize_as = "Pulled", serialize_as = "serde_with::DisplayFromStr")]
    pub image: I,
    #[schemars(description = "Arguments that replace its image's command, run through its image's entrypoint.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Each variable its image reads, with its value.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    #[serde(default)]
    pub env: BTreeMap<ContainerVariable, String> = BTreeMap::new(),
    #[schemars(description = "When it stops existing: stable unless stated.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "How it is kept running.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Port it listens on, which a route to it and a `ready` probe naming no port reach.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Its output, which Docker's `json-file` driver writes and rotates.")]
    #[serde(default)]
    pub logs: Logs = Logs { .. },
    #[schemars(description = "Machine it runs on, which the resolver decides.")]
    #[serde(skip)]
    #[schemars(skip)]
    pub on: O,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, strum::EnumDiscriminants)]
#[schemars(description = "When a container stops existing.")]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[strum_discriminants(derive(Deserialize, derive_more::Display), serde(rename_all = "lowercase"), display(rename_all = "lowercase"))]
pub enum Lifetime {
    #[schemars(description = "Removed when it stops, or when its session's last connection closes.")]
    #[schemars(transform = Annotation::Builder { name: "ephemeral", module: "zirbana", positional: vec![] })]
    Ephemeral,
    #[schemars(description = "Removed once a time passes, which a stated condition renews.")]
    #[schemars(transform = Annotation::Builder { name: "expiring", module: "zirbana", positional: vec!["time"] })]
    Expiring {
        #[schemars(description = "Time until it is removed.")]
        time: Duration,
        #[schemars(description = "What renews that time.")]
        renew: Option<Renew>,
    },
    #[schemars(description = "Removed by a stated act of a person alone.")]
    #[schemars(transform = Annotation::Builder { name: "stable", module: "zirbana", positional: vec![] })]
    #[default]
    Stable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "What renews an expiring container's time.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Renew {
    #[schemars(description = "An act through the engine, or traffic of the container.")]
    Activity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Log file limits for a Docker container or a launchd job.")]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the `json-file` option it sets, `max-size` and `max-file`")]
pub struct Logs {
    #[schemars(description = "Size at which a file rotates: 50 MB unless stated.")]
    pub max_size: Size = Size(NonZero::new(50_000_000).unwrap()),
    #[schemars(description = "Maximum number of files including the active log. By default only the active log remains.")]
    pub max_files: NonZero<u32> = NonZero::<u32>::MIN,
}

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
