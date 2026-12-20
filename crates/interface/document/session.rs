use std::collections::BTreeMap;

use nutype::nutype;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, SerializeDisplay, serde_as};

use crate::catalog::Property;
use crate::service::Request;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum ServeMethod {
    Hold,
}

#[derive(Debug, Clone, Copy, derive_more::Display, derive_more::FromStr, strum::IntoStaticStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum AttachMethod {
    Fixture,
    Release,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FixtureInstance {
    #[default]
    Shared,
    Own,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const FIXTURE: &str = AttachMethod::Fixture.into_str();

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(validate(not_empty), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr, SerializeDisplay))]
pub struct Label(String);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HoldParams {
    pub label: Label,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseParams {
    pub handle: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureParams {
    pub request: Request,
    #[serde(default)]
    pub instance: FixtureInstance,
}

#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FixtureResult {
    pub handle: u64,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub values: BTreeMap<Property, String>,
}
