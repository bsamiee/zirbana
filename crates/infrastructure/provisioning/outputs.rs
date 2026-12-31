use core::fmt::{self, Display};
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::SerializeAs;

use crate::graph::{Wait, waiting};
use crate::resources::{Resource, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "Outputs", bound = "R: JsonSchema, R::Outputs: JsonSchema")]
pub struct Outputs<R: Resources> {
    pub values: R::Outputs,
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(skip)]
    pub secrets: R::Secrets,
}

impl<R: Resources> Default for Outputs<R> {
    fn default() -> Self { Self::new(R::Outputs::default()) }
}

impl<R: Resources> Outputs<R> {
    pub fn new(values: impl Into<R::Outputs>) -> Self { Self { values: values.into(), secrets: R::Secrets::default() } }

    pub fn with_secrets(self, secrets: impl Into<R::Secrets>) -> Self { Self { secrets: secrets.into(), ..self } }

    pub fn redacted(self) -> Self { Self::new(self.values) }

    // --- [KINDS]

    pub fn of<K: Resource<R>>(values: K::Outputs) -> Self { Self::new(K::into_outputs(values)) }

    pub fn confidential<K: Resource<R>>(values: K::Outputs, secrets: K::Secrets) -> Self { Self { secrets: K::into_secrets(secrets), ..Self::of::<K>(values) } }

    pub fn values_of<K: Resource<R>>(&self) -> Option<&K::Outputs> { K::outputs(&self.values) }

    pub fn secrets_of<K: Resource<R>>(&self) -> Option<&K::Secrets> { K::secrets(&self.secrets) }
}

// --- [SECRETS]

#[derive(Debug, Clone, derive_more::Deref, derive_more::From, Deserialize)]
#[serde(transparent)]
pub struct Secret(SecretString);

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool { self.expose_secret() == other.expose_secret() }
}

impl Eq for Secret {}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Exposed::serialize_as(&self.0, serializer) }
}

#[derive(Debug)]
pub struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
}

// --- [READINGS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "state", content = "value", rename_all = "camelCase", bound(deserialize = "Address: Ord + Deserialize<'de>, T: Deserialize<'de>"))]
pub enum Reading<Address, T> {
    Unknown,
    Pending(BTreeMap<Address, Wait>),
    Failed(BTreeMap<Address, String>),
    Absent,
    Value(T),
}

impl<Address, T> Reading<Address, T> {
    pub fn value(self) -> Option<T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unknown | Self::Pending(_) | Self::Failed(_) | Self::Absent => None,
        }
    }

    pub fn map<U>(self, project: impl FnOnce(T) -> U) -> Reading<Address, U> {
        match self {
            Self::Unknown => Reading::Unknown,
            Self::Pending(needs) => Reading::Pending(needs),
            Self::Failed(failures) => Reading::Failed(failures),
            Self::Absent => Reading::Absent,
            Self::Value(value) => Reading::Value(project(value)),
        }
    }
}

impl<Address, T: PartialEq> Reading<Address, T> {
    pub fn differs(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Value(value), Self::Value(other)) => value != other,
            (Self::Value(_), Self::Absent) | (Self::Absent, Self::Value(_)) => true,
            (Self::Absent, Self::Absent) | (Self::Unknown | Self::Pending(_) | Self::Failed(_), _) | (_, Self::Unknown | Self::Pending(_) | Self::Failed(_)) => false,
        }
    }
}

impl<Address: Display, T: Display> Display for Reading<Address, T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => out.write_str("unknown"),
            Self::Pending(needs) => waiting(needs).fmt(out),
            Self::Failed(failures) => write!(out, "unread, as {}", failures.iter().format_with("; ", |(address, failure), text| text(&format_args!("{address} failed: {failure}")))),
            Self::Absent => out.write_str("absent"),
            Self::Value(value) => write!(out, "{value}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }
