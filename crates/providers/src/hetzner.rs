//! Hetzner Cloud: a rented server.

use schemars::JsonSchema;
use serde::Deserialize;

/// A server Hetzner rents, by its plan and its region, each held as written for Hetzner to refuse at planning (decisions 183 and 185).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "HetznerServer")]
pub struct Server {
    /// Plan of the server, Hetzner's server type.
    pub size: String,
    /// Region of the server, Hetzner's location, which Hetzner computes where it is left out.
    pub region: Option<String>,
}
