use core::fmt::{self, Display};
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;
use serde_with::{SerializeAs, serde_as};

use crate::errors::{Fault, Unusable};
use crate::graph::{Wait, waiting};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "visibility", rename_all = "camelCase", deny_unknown_fields)]
pub enum Output {
    Public { schema: Cow<'static, str> },
    Secret,
}

impl Output {
    #[must_use]
    pub fn of<T: JsonSchema>() -> Self { Self::Public { schema: T::schema_id() } }
}

// --- [VALUES]

#[derive(Debug)]
pub struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    pub values: BTreeMap<String, Value>,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub secrets: BTreeMap<String, SecretString>,
}

impl Outputs {
    pub fn with(mut self, name: impl Into<String>, value: &impl Serialize) -> Result<Self, serde_json::Error> {
        self.values.insert(name.into(), serde_json::to_value(value)?);
        Ok(self)
    }

    #[must_use]
    pub fn with_secret(mut self, name: impl Into<String>, value: SecretString) -> Self {
        self.secrets.insert(name.into(), value);
        self
    }

    pub fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, serde_path_to_error::Error<serde_json::Error>> { self.reading::<!, T>(name).map(Reading::value) }

    pub fn reading<Address, T: DeserializeOwned>(&self, name: &str) -> Result<Reading<Address, T>, serde_path_to_error::Error<serde_json::Error>> {
        match self.values.get(name) {
            None => Ok(Reading::Unknown),
            Some(Value::Null) => Ok(Reading::Absent),
            Some(value) => serde_path_to_error::deserialize(value).map(Reading::Value),
        }
    }

    pub fn check(&self, declared: &BTreeMap<String, Output>) -> Result<(), Fault> {
        let ambiguous = self.secrets.keys().find(|name| self.values.contains_key(*name)).map(|name| (name, Unusable::Visibility));
        let mismatch = || {
            declared.iter().find_map(|(name, output)| {
                let (supplied, other) = match output {
                    Output::Public { .. } => (self.values.contains_key(name), self.secrets.contains_key(name)),
                    Output::Secret => (self.secrets.contains_key(name), self.values.contains_key(name)),
                };
                (!supplied).then(|| (name, if other { Unusable::Visibility } else { Unusable::Missing }))
            })
        };
        ambiguous.or_else(mismatch).map_or(Ok(()), |(name, source)| Err(Fault::Unusable { name: name.clone(), source }))
    }
}

impl PartialEq for Outputs {
    fn eq(&self, other: &Self) -> bool {
        let [own, others] = [self, other].map(|outputs| outputs.secrets.iter().map(|(name, secret)| (name, secret.expose_secret())));
        self.values == other.values && own.eq(others)
    }
}

// --- [READINGS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "state", content = "value", rename_all = "camelCase", bound(deserialize = "Address: Ord + Deserialize<'de>, T: Deserialize<'de>"))]
pub enum Reading<Address, T = Value> {
    Unknown,
    Pending(BTreeMap<Address, Wait>),
    Failed(BTreeMap<Address, String>),
    Absent,
    Value(T),
}

impl<Address, T> Reading<Address, T> {
    #[must_use]
    pub fn value(self) -> Option<T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unknown | Self::Pending(_) | Self::Failed(_) | Self::Absent => None,
        }
    }

    #[must_use]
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
    #[must_use]
    pub fn differs(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Value(value), Self::Value(other)) => value != other,
            (Self::Value(_), Self::Absent) | (Self::Absent, Self::Value(_)) => true,
            (Self::Absent, Self::Absent) | (Self::Unknown | Self::Pending(_) | Self::Failed(_), _) | (_, Self::Unknown | Self::Pending(_) | Self::Failed(_)) => false,
        }
    }
}

impl<Address> From<Value> for Reading<Address> {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::Absent,
            value => Self::Value(value),
        }
    }
}

impl<Address> From<Option<Value>> for Reading<Address> {
    fn from(value: Option<Value>) -> Self { value.map_or(Self::Absent, Self::from) }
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
