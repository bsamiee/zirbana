use core::num::NonZero;

use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Provider, Resource, Standing};

use crate::servers::{Endpoint, Server};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "digitalocean")]
mod digitalocean;

#[cfg(feature = "digitalocean")]
pub use digitalocean::held;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub server: String,
    pub database: String,
    pub user: Option<String>,
    pub size: NonZero<u32>,
    pub endpoints: Vec<Endpoint>,
    pub connection_name: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub server: &'input Observation<Server>,
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = NonZero<u32>;

    fn compare(found: &Observation<Self>, size: &NonZero<u32>, _: Provider) -> Standing { if found.observed.size == *size { Standing::Settled } else { Standing::Differs } }
}
