use core::iter;
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_catalog::Category;
use zirbana_providers::{backblaze, cloudflare, digitalocean};
use zirbana_types::{By, Field, Form, Object, Refusal, Subject};

use crate::{Environment, Ssh};

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "What a machine runs on: a server a vendor rents, or a machine a project owns.")]
pub enum Capacity {
    #[schemars(description = "A machine a project owns, reached over SSH.")]
    #[serde(rename = "ssh")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ssh", "module": "zirbana", "positional": [] } }))]
    Ssh(#[serde_as(deserialize_as = "Object<Ssh>")] Ssh),
    #[schemars(description = "A server DigitalOcean rents.")]
    #[serde(rename = "digitalocean.server")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "server", "module": "zirbana/digitalocean", "positional": [] } }))]
    Digitalocean(#[serde_as(deserialize_as = "Object<digitalocean::Server>")] digitalocean::Server),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A zone an environment and its routes answer under, at the vendor that serves its names.")]
pub enum Zone {
    #[schemars(description = "A zone of Cloudflare.")]
    #[serde(rename = "cloudflare.zone")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } }))]
    Cloudflare(#[serde_as(deserialize_as = "Object<cloudflare::Zone>")] cloudflare::Zone),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "The private network every machine of the backend and its CI join (decision 621).")]
pub enum Network {
    #[schemars(description = "The tailnet the credential of Tailscale owns, which the engine joins machines to and never creates.")]
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "tailnet", "module": "zirbana/tailscale", "positional": [] } }))]
    Tailscale,
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A bucket a person named at a vendor, as `backup` holds it.")]
pub enum Bucket {
    #[schemars(description = "A bucket of Backblaze B2.")]
    #[serde(rename = "backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": ["bucket"] } }))]
    Backblaze(#[serde_as(deserialize_as = "Object<backblaze::B2>")] backblaze::B2),
    #[schemars(description = "A bucket of Cloudflare R2.")]
    #[serde(rename = "cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } }))]
    Cloudflare(#[serde_as(deserialize_as = "Object<cloudflare::R2>")] cloudflare::R2),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A member of the catalog that serves its category in place of the category's default.")]
#[serde(rename_all = "lowercase")]
pub enum Member {
    #[schemars(description = "The member `rustfs`, for object storage.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rustfs", "module": "zirbana", "positional": [] } }))]
    Rustfs,
}

#[must_use]
pub const fn offered(form: Form) -> Option<Category> {
    match form {
        Form::Backblaze | Form::Cloudflare => Some(Category::ObjectStorage),
        Form::Doppler => None,
    }
}

pub(crate) fn broken<'document>(network: Option<Network>, forms: &[Form], environments: &'document [Environment]) -> impl Iterator<Item = Refusal> + use<'document> {
    let stored = forms.iter().any(|form| offered(*form) == Some(Category::ObjectStorage));
    let twice = forms.iter().map(|form| offered(*form)).collect::<BTreeSet<_>>().len() < forms.len();
    let doubled = twice.then_some(Refusal::Unhonored { subject: Subject::Backend, field: Field::Forms, by: By::Twice });
    let lacking = environments.iter().filter(|environment| !environment.machines.is_empty()).flat_map(move |environment| {
        let unmet = [(network.is_none(), By::NoNetwork), (!stored, By::NoStore)].into_iter().filter(|(unmet, _)| *unmet);
        unmet.map(|(_, by)| Refusal::Unhonored { subject: Subject::from(&environment.id), field: Field::Machines, by })
    });
    iter::chain(doubled, lacking)
}
