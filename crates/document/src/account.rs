//! The account of a backend, each slot that holds a vendor's or a member's value, and the rules across them.
//!
//! A slot is a plain enum of its forms (decision 126), each tagged by its vendor's module, a dot, and its builder as one key holding its fields,
//! or as that text where it holds no field (decision 197), and a member by its builder's name alone.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_providers::{backblaze, cloudflare, doppler, github, hetzner};
use zirbana_types::{By, Field, Object, Refusal, Subject, Word};

use crate::document::duplicates;
use crate::{Environment, Ssh};

/// What a backend holds at its vendors, every field optional, since a backend with `local` alone needs no account.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The repository the definition sits in, read from its remote.
    pub repository: Option<Repository> = None,
    /// Zones whose host names routes answer.
    #[serde(default)]
    pub zones: Vec<Zone> = Vec::new(),
    /// The private network machines join, where they are reached at their public address otherwise.
    #[serde_as(deserialize_as = "Option<Word<Network>>")]
    pub network: Option<Network> = None,
    /// The secret store, which holds secret values, each vendor's credential, the root key of stored state, and the key of an owned machine.
    pub secrets: Option<Secrets> = None,
    /// The bucket that holds stored state, which any environment with machines needs.
    pub store: Option<Bucket> = None,
}

/// What a machine runs on: a server a vendor rents, or a machine a project owns.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Capacity {
    /// A machine a project owns, reached over SSH.
    #[serde(rename = "ssh")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ssh", "module": "zirbana", "positional": [] } }))]
    Ssh(#[serde_as(deserialize_as = "Object<Ssh>")] Ssh),
    /// A server Hetzner rents.
    #[serde(rename = "hetzner.server")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": [] } }))]
    Hetzner(#[serde_as(deserialize_as = "Object<hetzner::Server>")] hetzner::Server),
}

/// The repository a definition sits in, at its host.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Repository {
    /// A repository of GitHub.
    #[serde(rename = "github.repository")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "repository", "module": "zirbana/github", "positional": [] } }))]
    Github(#[serde_as(deserialize_as = "Object<github::Repository>")] github::Repository),
}

/// A zone of the account, at the vendor that serves its names.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Zone {
    /// A zone of Cloudflare.
    #[serde(rename = "cloudflare.zone")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } }))]
    Cloudflare(#[serde_as(deserialize_as = "Object<cloudflare::Zone>")] cloudflare::Zone),
}

/// The private network machines join.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Network {
    /// The tailnet the credential of Tailscale owns, which the engine joins machines to and never creates.
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "tailnet", "module": "zirbana/tailscale", "positional": [] } }))]
    Tailscale,
}

/// The secret store of the account.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Secrets {
    /// A project of Doppler.
    #[serde(rename = "doppler.project")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "project", "module": "zirbana/doppler", "positional": ["name"] } }))]
    Doppler(#[serde_as(deserialize_as = "Object<doppler::Project>")] doppler::Project),
}

/// A bucket a person named at a vendor, as `store` and `backup` hold it.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Bucket {
    /// A bucket of Backblaze B2.
    #[serde(rename = "backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": ["bucket"] } }))]
    Backblaze(#[serde_as(deserialize_as = "Object<backblaze::B2>")] backblaze::B2),
    /// A bucket of Cloudflare R2.
    #[serde(rename = "cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } }))]
    Cloudflare(#[serde_as(deserialize_as = "Object<cloudflare::R2>")] cloudflare::R2),
}

/// A vendor's form one category of an environment takes, its tag alone, since the engine names each bucket of a form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
pub enum Form {
    /// Backblaze B2, for object storage.
    #[serde(rename = "backblaze.b2")]
    #[display("backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": [] } }))]
    Backblaze,
    /// Cloudflare R2, for object storage.
    #[serde(rename = "cloudflare.r2")]
    #[display("cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } }))]
    Cloudflare,
}

/// A member of the catalog that serves its category in place of the category's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Member {
    /// The member `rustfs`, for object storage.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rustfs", "module": "zirbana", "positional": [] } }))]
    Rustfs,
}

/// Each rule across the account and the vendor values of each environment it breaks: one zone stated twice in `zones` (decision 370), with no
/// store, each environment with machines, and with no secret store, each slot of the account, each machine, and each slot of an environment that
/// holds a vendor's value (decision 162), once per slot.
pub(crate) fn broken<'document>(account: Option<&'document Account>, environments: &'document [Environment]) -> impl Iterator<Item = Refusal> {
    let repeats = account.into_iter().flat_map(|account| duplicates(account.zones.iter().map(|Zone::Cloudflare(zone)| &zone.id), Subject::Account));
    let stated = account.into_iter().flat_map(|Account { repository, zones, network, secrets: _, store }| {
        let held = [(Field::Repository, repository.is_some()), (Field::Zones, !zones.is_empty()), (Field::Network, network.is_some()), (Field::Store, store.is_some())];
        held.into_iter().filter_map(|(field, held)| held.then_some((Subject::Account, field)))
    });
    let held = environments.iter().flat_map(|environment| {
        let machines = environment.machines.iter().map(|machine| (Subject::from(&machine.id), Field::Capacity));
        let held = [(Field::Forms, !environment.forms.is_empty()), (Field::Backup, environment.backup.is_some())];
        machines.chain(held.into_iter().filter_map(|(field, held)| held.then(|| (Subject::from(&environment.id), field))))
    });
    let unsecured = account.is_none_or(|account| account.secrets.is_none()).then_some(stated.chain(held));
    let unsecured = unsecured.into_iter().flatten().map(|(subject, field)| Refusal::Unhonored { subject, field, by: By::NoSecrets });
    let placing = environments.iter().filter(|environment| !environment.machines.is_empty());
    let unstored = account.is_none_or(|account| account.store.is_none()).then_some(placing).into_iter().flatten();
    repeats.chain(unstored.map(|environment| Refusal::Unhonored { subject: Subject::from(&environment.id), field: Field::Machines, by: By::NoStore })).chain(unsecured)
}
