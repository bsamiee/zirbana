use core::iter;
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana_providers::{backblaze, category, cloudflare, digitalocean};
use zirbana_types::{By, Category, Field, Refusal, Subject, Vendor};

use crate::{Environment, Ssh};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "The private network every machine of the backend and its CI join.")]
pub enum Network {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(description = "The tailnet the credential of Tailscale owns, which the engine joins machines to and never creates.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "tailnet", "module": "zirbana/tailscale", "positional": [] } }))]
    Tailscale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A member of the catalog that serves its category in place of the category's default.")]
#[serde(rename_all = "lowercase")]
pub enum Member {
    #[schemars(description = "The member `rustfs`, for object storage.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rustfs", "module": "zirbana", "positional": [] } }))]
    Rustfs,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "What a machine runs on: a server a vendor rents, or a machine a project owns.")]
pub enum Capacity {
    #[serde(rename = "ssh")]
    #[schemars(description = "A machine a project owns, reached over SSH.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ssh", "module": "zirbana", "positional": [] } }))]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.server")]
    #[schemars(description = "A Droplet DigitalOcean rents, by its size and an optional region.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "server", "module": "zirbana/digitalocean", "positional": [] } }))]
    Digitalocean(digitalocean::Server),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A zone an environment and its routes answer under, at the vendor that serves its names.")]
pub enum Zone {
    #[serde(rename = "cloudflare.zone")]
    #[schemars(description = "A zone of Cloudflare, by its domain.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } }))]
    Cloudflare(cloudflare::Zone),
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A bucket a person named at a vendor, as `backup` holds it.")]
pub enum Bucket {
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "A bucket of Backblaze B2, which holds a backup alone and serves no app's object storage.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": ["bucket"] } }))]
    Backblaze(backblaze::B2),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "A bucket of Cloudflare R2.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } }))]
    Cloudflare(cloudflare::R2),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn broken<'document>(network: Option<Network>, forms: &[Vendor], environments: &'document [Environment]) -> impl Iterator<Item = Refusal> + use<'document> {
    let served = forms.iter().map(|form| category(*form)).collect::<BTreeSet<_>>();
    let doubled = (served.len() < forms.len()).then_some(Refusal::Unhonored { subject: Subject::Backend, field: Field::Forms, by: By::Twice });
    let unmet = [network.is_none().then_some(By::NoNetwork), (!served.contains(&Some(Category::ObjectStorage))).then_some(By::NoStore)];
    let lacking = environments.iter().filter(|environment| !environment.machines.is_empty()).flat_map(move |environment| {
        let subject = Subject::from(&environment.id);
        unmet.into_iter().flatten().map(move |by| Refusal::Unhonored { subject: subject.clone(), field: Field::Machines, by })
    });
    iter::chain(doubled, lacking)
}
