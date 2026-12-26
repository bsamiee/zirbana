use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;

use heck::AsShoutySnakeCase;
use itertools::{Either, Itertools};
use secrecy::ExposeSecret;
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::names::{Key, VariableName};
use zirbana::network::{Mesh, Provider};
use zirbana::provider::{DnsZone, Store, incus};
use zirbana::reference::{Id, Kind};

use super::Secrets;
use super::providers::Place;

// --- [VALUES] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialSets {
    any: &'static [&'static [&'static str]],
    pub(super) beside: Option<&'static str> = None,
    ambient: bool = false,
}

impl CredentialSets {
    pub(super) fn first_complete<V>(self, value: impl Fn(&'static str) -> Option<V>, allows_login: bool) -> Option<(&'static [&'static str], Vec<V>)> {
        let complete = self.any.iter().find_map(|&names| Some((names, names.iter().copied().map(&value).collect::<Option<_>>()?)));
        complete.or_else(|| (self.ambient && allows_login && self.any.iter().copied().flatten().all(|&name| value(name).is_none())).then(<_>::default))
    }
}

pub(super) const AWS_KEY: &[&str] = &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"];
pub(super) const AWS: CredentialSets = CredentialSets { any: &[AWS_KEY, &["AWS_ROLE_ARN", "AWS_WEB_IDENTITY_TOKEN_FILE"]], beside: Some("AWS_SESSION_TOKEN"), ambient: true };

const AZURE_CLIENT: &str = "AZURE_CLIENT_ID";
const AZURE_TENANT: &str = "AZURE_TENANT_ID";
pub(super) const AZURE_SECRET: &[&str] = &[AZURE_TENANT, AZURE_CLIENT, "AZURE_CLIENT_SECRET"];
pub(super) const AZURE_TOKEN: &[&str] = &["AZURE_ACCESS_TOKEN"];
pub(super) const AZURE_GITHUB: &[&str] = &["AZURE_GITHUB_TENANT_ID", "AZURE_GITHUB_CLIENT_ID"];
pub(super) const AZURE_AUDIENCE: &str = "AZURE_OIDC_AUDIENCE";
pub(super) const AZURE: CredentialSets = CredentialSets {
    any: &[AZURE_TOKEN, AZURE_SECRET, &[AZURE_TENANT, AZURE_CLIENT, "AZURE_FEDERATED_TOKEN_FILE"], AZURE_GITHUB, &[AZURE_CLIENT]],
    beside: Some("AZURE_AUTHORITY_HOST"),
    ambient: true,
};

pub(super) const GOOGLE_KEY: &[&str] = &["GOOGLE_SERVICE_ACCOUNT_JSON"];
pub(super) const GOOGLE: CredentialSets = CredentialSets { any: &[GOOGLE_KEY, &["GOOGLE_EXTERNAL_ACCOUNT_JSON"]], ambient: true, .. };

const CLOUDFLARE_TOKEN: &str = "CLOUDFLARE_API_TOKEN";
const R2_ENDPOINT: &str = "R2_ENDPOINT";
const R2_ID: &str = "R2_ACCESS_KEY_ID";
const R2_SECRET: &str = "R2_SECRET_ACCESS_KEY";
pub(super) const CLOUDFLARE: CredentialSets = CredentialSets { any: &[&[CLOUDFLARE_TOKEN]], .. };
pub(super) const R2: CredentialSets = CredentialSets { any: &[&[R2_ID, R2_SECRET, R2_ENDPOINT]], beside: Some("R2_SESSION_TOKEN"), .. };
const R2_BUCKETS: CredentialSets = CredentialSets { any: &[&[CLOUDFLARE_TOKEN, R2_ID, R2_SECRET, R2_ENDPOINT]], ..R2 };

pub(super) const BACKBLAZE: CredentialSets = CredentialSets { any: &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]], .. };
pub(super) const DIGITALOCEAN: CredentialSets = CredentialSets { any: &[&["DIGITALOCEAN_TOKEN"], &["DIGITALOCEAN_ACCESS_TOKEN"]], .. };
pub(super) const HOSTINGER: CredentialSets = CredentialSets { any: &[&["HOSTINGER_API_TOKEN"]], .. };
pub(super) const INCUS: CredentialSets = CredentialSets { any: &[&["INCUS_CLIENT_IDENTITY"]], beside: Some("INCUS_SERVER_CA"), .. };
pub(super) const NETBIRD: CredentialSets = CredentialSets { any: &[&["NETBIRD_TOKEN"]], .. };
pub(super) const POSTGRES: CredentialSets = CredentialSets { any: &[&["PGPASSWORD"]], .. };
pub(super) const S3: CredentialSets = CredentialSets { any: &[&["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"]], beside: Some("S3_SESSION_TOKEN"), .. };
pub(super) const SPACES: CredentialSets = CredentialSets { any: &[&["SPACES_KEY", "SPACES_SECRET"]], .. };
pub(super) const TAILSCALE: CredentialSets = CredentialSets { any: &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]], .. };

pub const DOPPLER_TOKEN: &str = "DOPPLER_TOKEN";
pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";
const APP_VARIABLE_PREFIX: &str = "ZIRBANA_APP_";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Secret {
    Named(VariableName),
    Credential { scope: Option<VariableName>, sets: CredentialSets },
}

impl Secret {
    pub(super) fn credential(scope: Option<&VariableName>, sets: CredentialSets) -> Self { Self::Credential { scope: scope.cloned(), sets } }

    pub(crate) fn of_capacity(capacity: &Capacity, scope: Option<&VariableName>) -> Option<Self> {
        let place = Place::of_capacity(capacity, None).filter(|_| !matches!(capacity, Capacity::Incus(incus::Machine { endpoint: incus::Endpoint::Unix(_), .. })))?;
        Some(Self::credential(scope.or_else(|| capacity.credential_scope()), place.supplier().1))
    }

    pub(super) fn of_zone(zone: &DnsZone) -> Option<Self> {
        let sets = if matches!(zone, DnsZone::Cloudflare(_)) { CLOUDFLARE } else { Place::of_zone(zone)?.supplier().1 };
        Some(Self::credential(zone.credential_scope(), sets))
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        match self {
            Self::Named(name) => Either::Left(iter::once(Cow::Borrowed(name.as_ref()))),
            Self::Credential { scope, sets } => {
                let names = sets.any.iter().copied().flatten().copied().chain(sets.beside).chain((*sets == AZURE).then_some(AZURE_AUDIENCE));
                Either::Right(names.map(move |name| credential_variable(scope.as_ref(), name)))
            }
        }
    }

    pub(crate) fn supplied(&self, held: &Secrets) -> Option<BTreeMap<String, String>> {
        let value = |name: Cow<'_, str>| Some((name.to_string(), held.names.get(name.as_ref())?.expose_secret().to_owned()));
        match self {
            Self::Named(_) => Some(self.variables().filter_map(value).collect()),
            Self::Credential { scope, sets } => {
                let read = |name| value(credential_variable(scope.as_ref(), name));
                let Some((names, required)) = sets.first_complete(read, held.is_ambient() && scope.is_none()) else { return Some(BTreeMap::new()) };
                let beside = sets.beside.filter(|_| *sets != AWS || names == AWS_KEY);
                let optional = beside.into_iter().chain((names == AZURE_GITHUB).then_some(AZURE_AUDIENCE)).filter_map(read);
                (!names.is_empty()).then(|| required.into_iter().chain(optional).collect())
            }
        }
    }

    pub(crate) fn is_supplied(&self, held: impl Fn(&str) -> bool, allows_login: bool) -> bool {
        match self {
            Self::Named(name) => held(name.as_ref()),
            Self::Credential { scope, sets } => sets.first_complete(|name| held(&credential_variable(scope.as_ref(), name)).then_some(()), allows_login && scope.is_none()).is_some(),
        }
    }

    pub(crate) fn shares_login(&self, held: &Secrets, other: &VariableName) -> bool {
        let Self::Credential { scope, sets } = self else { return false };
        let login = |prefix: Option<&VariableName>| sets.first_complete(|name| held.names.get(credential_variable(prefix, name).as_ref()).map(ExposeSecret::expose_secret), false);
        login(scope.as_ref()).zip(login(Some(other))).is_some_and(|(writer, deletion)| writer == deletion)
    }
}

impl From<&Store> for Secret {
    fn from(store: &Store) -> Self { Self::for_store(store, store.credential_scope()) }
}

impl Secret {
    pub(crate) fn for_store(store: &Store, scope: Option<&VariableName>) -> Self {
        let sets = match store {
            Store::Aws(_) => AWS,
            Store::Azure(_) => AZURE,
            Store::Backblaze(_) => BACKBLAZE,
            Store::Cloudflare(_) => R2,
            Store::Compatible(_) => S3,
            Store::Google(_) => GOOGLE,
            Store::Postgres(_) => POSTGRES,
        };
        Self::credential(scope, sets)
    }
}

impl From<&HostedService> for Secret {
    fn from(offering: &HostedService) -> Self {
        let sets = match offering {
            HostedService::AwsRds(_) | HostedService::AwsObjectStorage(_) => AWS,
            HostedService::AzurePostgres(_) => AZURE,
            HostedService::GoogleCloudSql(_) => GOOGLE,
            HostedService::DigitaloceanPostgres(_) => DIGITALOCEAN,
            HostedService::DigitaloceanSpaces(_) => SPACES,
            HostedService::CloudflareR2 {} => R2_BUCKETS,
        };
        Self::credential(offering.terms().credential, sets)
    }
}

impl From<&Mesh> for Secret {
    fn from(mesh: &Mesh) -> Self {
        let sets = match mesh {
            Mesh::Netbird { .. } => NETBIRD,
            Mesh::Tailscale { .. } => TAILSCALE,
        };
        Self::credential(mesh.credential_scope(), sets)
    }
}

impl From<&Provider> for Secret {
    fn from(provider: &Provider) -> Self { Self::credential(provider.credential_scope(), Place::from(provider).supplier().1) }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "secret `{name}`"),
            Self::Credential { scope, sets } => {
                let row = |names: &&[&str]| names.iter().map(|name| format!("`{}`", credential_variable(scope.as_ref(), name))).join(" with ");
                write!(f, "credential {}", sets.any.iter().map(row).format(", or "))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn credential_variable<'variable>(scope: Option<&VariableName>, name: &'variable str) -> Cow<'variable, str> {
    scope.map_or(Cow::Borrowed(name), |scope| Cow::Owned(format!("{scope}_{name}")))
}

pub(crate) fn app_secret(app: &Id<{ Kind::App }>, key: &Key, name: Option<&VariableName>) -> VariableName {
    name.cloned().unwrap_or_else(|| variable(format!("{APP_VARIABLE_PREFIX}{}__{}", AsShoutySnakeCase(app.name().as_ref()), AsShoutySnakeCase(key.as_ref()))))
}

pub(crate) fn is_app_variable(name: &OsStr) -> bool { name.as_encoded_bytes().starts_with(APP_VARIABLE_PREFIX.as_bytes()) }

pub(crate) fn machine_variable(machine: &Id<{ Kind::Machine }>) -> VariableName { variable(format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.name().as_ref()))) }

#[expect(clippy::expect_used, reason = "A name or key in upper snake case after `ZIRBANA_` is a variable name")]
fn variable(text: String) -> VariableName { VariableName::try_new(text).expect("a variable name") }
