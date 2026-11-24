//! The account of a backend, each slot that holds a vendor's or a member's value, and the rules across them.
//!
//! A slot is a plain enum of its forms (decision 126), each tagged by its vendor's module, a dot, and its builder as one key holding its fields,
//! or as that text where it holds no field (decision 197), and a member by its builder's name alone.

use core::marker::PhantomData;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::{Error as _, IntoDeserializer as _, MapAccess};
use serde_with::serde_as;
use zirbana_providers::{backblaze, cloudflare, doppler, github, hetzner};
use zirbana_types::{By, ExternallyTagged, Field, Object, Refusal, Subject, Tagged, Word};

use crate::document::duplicates;
use crate::{Environment, Ssh};

/// What a backend holds at its vendors, every field optional, since a backend with `local` alone needs no account (decision 179).
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The repository the definition sits in, read from its remote.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Repository>>")]
    pub repository: Option<Repository>,
    /// Zones whose host names routes answer.
    #[serde_as(deserialize_as = "Vec<ExternallyTagged<Zone>>")]
    #[serde(default)]
    pub zones: Vec<Zone>,
    /// The private network machines join, where they are reached at their public address otherwise.
    #[serde_as(deserialize_as = "Option<Word<Network>>")]
    pub network: Option<Network>,
    /// The secret store, which holds secret values, each vendor's credential, the root key of stored state, and the key of an owned machine.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Secrets>>")]
    pub secrets: Option<Secrets>,
    /// The bucket that holds stored state, which any environment with machines needs.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Bucket>>")]
    pub store: Option<Bucket>,
}

/// What a machine runs on: a server a vendor rents, or a machine a project owns.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
pub enum Capacity {
    /// A machine a project owns, reached over SSH (decision 186).
    #[schemars(rename = "ssh")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ssh", "module": "zirbana", "positional": [] } }))]
    Ssh(Ssh),
    /// A server Hetzner rents.
    #[schemars(rename = "hetzner.server")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": [] } }))]
    Hetzner(hetzner::Server),
}

/// The repository a definition sits in, at its host.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
pub enum Repository {
    /// A repository of GitHub.
    #[schemars(rename = "github.repository")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "repository", "module": "zirbana/github", "positional": [] } }))]
    Github(github::Repository),
}

/// A zone of the account, at the vendor that serves its names.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
pub enum Zone {
    /// A zone of Cloudflare.
    #[schemars(rename = "cloudflare.zone")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } }))]
    Cloudflare(cloudflare::Zone),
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
#[derive(Debug, PartialEq, Eq, JsonSchema)]
pub enum Secrets {
    /// A project of Doppler.
    #[schemars(rename = "doppler.project")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "project", "module": "zirbana/doppler", "positional": ["name"] } }))]
    Doppler(doppler::Project),
}

/// A bucket a person named at a vendor, as `store` and `backup` hold it.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
pub enum Bucket {
    /// A bucket of Backblaze B2.
    #[schemars(rename = "backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": ["bucket"] } }))]
    Backblaze(backblaze::B2),
    /// A bucket of Cloudflare R2.
    #[schemars(rename = "cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } }))]
    Cloudflare(cloudflare::R2),
}

/// A vendor's form one category of an environment takes, its tag alone, since the engine names each bucket of a form (decisions 168 and 188).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum Form {
    /// Backblaze B2, for object storage.
    #[serde(rename = "backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": [] } }))]
    Backblaze,
    /// Cloudflare R2, for object storage.
    #[serde(rename = "cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } }))]
    Cloudflare,
}

/// A member of the catalog that serves its category in place of the category's default.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Member {
    /// The member `rustfs`, for object storage.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "rustfs", "module": "zirbana", "positional": [] } }))]
    Rustfs,
}

/// Tag of each form of a capacity.
#[derive(Deserialize)]
enum CapacityTag {
    #[serde(rename = "ssh")]
    Ssh,
    #[serde(rename = "hetzner.server")]
    Hetzner,
}

/// Tag of the one form of a repository.
#[derive(Deserialize)]
enum RepositoryTag {
    #[serde(rename = "github.repository")]
    Github,
}

/// Tag of the one form of a zone.
#[derive(Deserialize)]
enum ZoneTag {
    #[serde(rename = "cloudflare.zone")]
    Cloudflare,
}

/// Tag of the one form of a secret store.
#[derive(Deserialize)]
enum SecretsTag {
    #[serde(rename = "doppler.project")]
    Doppler,
}

/// Tag of each form of a bucket.
#[derive(Deserialize)]
enum BucketTag {
    #[serde(rename = "backblaze.b2")]
    Backblaze,
    #[serde(rename = "cloudflare.r2")]
    Cloudflare,
}

/// The tag of the one entry of `map`, read as text and then as its tag, so that a key no form names is refused at the slot and not below it.
fn tag<'de, A, T>(map: &mut A, expected: &'static str) -> Result<T, A::Error>
where
    A: MapAccess<'de>,
    T: Deserialize<'de>,
{
    map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &expected)).and_then(|tag| T::deserialize(tag.into_deserializer()))
}

impl<'de> Tagged<'de> for Capacity {
    const EXPECTED: &'static str = "a capacity: one key of `ssh` or `hetzner.server` holding its fields";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match tag(&mut map, Self::EXPECTED)? {
            CapacityTag::Ssh => map.next_value_seed(Object(PhantomData)).map(Self::Ssh),
            CapacityTag::Hetzner => map.next_value_seed(Object(PhantomData)).map(Self::Hetzner),
        }
    }
}

impl<'de> Tagged<'de> for Repository {
    const EXPECTED: &'static str = "a repository: one key `github.repository` holding its fields";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match tag(&mut map, Self::EXPECTED)? {
            RepositoryTag::Github => map.next_value_seed(Object(PhantomData)).map(Self::Github),
        }
    }
}

impl<'de> Tagged<'de> for Zone {
    const EXPECTED: &'static str = "a zone: one key `cloudflare.zone` holding its fields";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match tag(&mut map, Self::EXPECTED)? {
            ZoneTag::Cloudflare => map.next_value_seed(Object(PhantomData)).map(Self::Cloudflare),
        }
    }
}

impl<'de> Tagged<'de> for Secrets {
    const EXPECTED: &'static str = "a secret store: one key `doppler.project` holding its fields";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match tag(&mut map, Self::EXPECTED)? {
            SecretsTag::Doppler => map.next_value_seed(Object(PhantomData)).map(Self::Doppler),
        }
    }
}

impl<'de> Tagged<'de> for Bucket {
    const EXPECTED: &'static str = "a bucket: one key of `backblaze.b2` or `cloudflare.r2` holding its fields";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match tag(&mut map, Self::EXPECTED)? {
            BucketTag::Backblaze => map.next_value_seed(Object(PhantomData)).map(Self::Backblaze),
            BucketTag::Cloudflare => map.next_value_seed(Object(PhantomData)).map(Self::Cloudflare),
        }
    }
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
