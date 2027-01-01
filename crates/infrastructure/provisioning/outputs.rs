use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::SerializeAs;

use crate::resources::{Resource, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(rename = "Outputs", bound = "R: JsonSchema, R::Outputs: JsonSchema")]
pub struct Outputs<R: Resources> {
    pub values: R::Outputs,
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(skip)]
    pub secrets: R::Secrets,
}

impl<R: Resources> Outputs<R> {
    pub fn new(values: impl Into<R::Outputs>) -> Self { Self { values: values.into(), secrets: R::Secrets::default() } }
    pub fn of<K: Resource<R>>(values: K::Outputs) -> Self { Self::new(K::into_outputs(values)) }
    pub fn confidential<K: Resource<R>>(values: K::Outputs, secrets: K::Secrets) -> Self { Self { secrets: K::into_secrets(secrets), ..Self::of::<K>(values) } }

    pub fn values_of<K: Resource<R>>(&self) -> Option<&K::Outputs> { K::outputs(&self.values) }
    pub fn secrets_of<K: Resource<R>>(&self) -> Option<&K::Secrets> { K::secrets(&self.secrets) }

    pub fn with_secrets(self, secrets: impl Into<R::Secrets>) -> Self { Self { secrets: secrets.into(), ..self } }
}

impl<R: Resources> Default for Outputs<R> {
    fn default() -> Self { Self::new(R::Outputs::default()) }
}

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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }
