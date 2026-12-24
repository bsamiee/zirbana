use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Fixed, Observation, Provider, Resource, Standing};

use crate::machines::Machine;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub architecture: Option<Arch>,
    pub minimum_disk_bytes: Option<u64>,
    pub created_at: Option<Timestamp>,
}

impl Resource for Image {
    type Request<'input> = &'input Observation<Machine>;
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}
