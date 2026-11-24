//! Doppler: the secret store.

use schemars::JsonSchema;
use serde::Deserialize;

/// A project of Doppler a person made before a first apply, which the engine reads and never creates (decision 191).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DopplerProject")]
pub struct Project {
    /// Slug Doppler gives the project, held as written for Doppler to refuse.
    pub name: String,
}
