use core::{fmt, iter};
use std::borrow::Cow;
use std::ffi::OsStr;

use heck::AsShoutySnakeCase;
use itertools::{Either, Itertools};
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::names::{Key, VariableName};
use zirbana::network::{Mesh, Provider};
use zirbana::provider::{DnsZone, Store, incus};
use zirbana::reference::{Id, Kind};

// --- [VALUES] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialSets(&'static [&'static [&'static str]]);

impl CredentialSets {
    pub(super) fn iter(self) -> impl Iterator<Item = &'static [&'static str]> { self.0.iter().copied() }
}

pub const AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
pub const AWS_ROLE_ARN: &str = "AWS_ROLE_ARN";
pub const AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";
pub const AWS_SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";
pub const AWS_WEB_IDENTITY_TOKEN_FILE: &str = "AWS_WEB_IDENTITY_TOKEN_FILE";
pub const AWS: CredentialSets = CredentialSets(&[&[AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY], &[AWS_ROLE_ARN, AWS_WEB_IDENTITY_TOKEN_FILE]]);

pub const AZURE_AUTHORITY_HOST: &str = "AZURE_AUTHORITY_HOST";
pub const AZURE_ACCESS_TOKEN: &str = "AZURE_ACCESS_TOKEN";
pub const AZURE_CLIENT_ID: &str = "AZURE_CLIENT_ID";
pub const AZURE_CLIENT_SECRET: &str = "AZURE_CLIENT_SECRET";
pub const AZURE_FEDERATED_TOKEN_FILE: &str = "AZURE_FEDERATED_TOKEN_FILE";
pub const AZURE_TENANT_ID: &str = "AZURE_TENANT_ID";
pub const AZURE: CredentialSets = CredentialSets(&[&[AZURE_ACCESS_TOKEN], &[AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET], &[AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_FEDERATED_TOKEN_FILE]]);

pub const BACKBLAZE: CredentialSets = CredentialSets(&[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]]);

pub const CLOUDFLARE: CredentialSets = CredentialSets(&[&["CLOUDFLARE_API_TOKEN"]]);
pub const R2: CredentialSets = CredentialSets(&[&["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT"]]);
pub const R2_SESSION_TOKEN: &str = "R2_SESSION_TOKEN";

pub const DIGITALOCEAN: CredentialSets = CredentialSets(&[&["DIGITALOCEAN_TOKEN"], &["DIGITALOCEAN_ACCESS_TOKEN"]]);
pub const SPACES: CredentialSets = CredentialSets(&[&["SPACES_KEY", "SPACES_SECRET"]]);

pub const DOPPLER_TOKEN: &str = "DOPPLER_TOKEN";
pub const DOPPLER: CredentialSets = CredentialSets(&[&[DOPPLER_TOKEN]]);

pub const GOOGLE_EXTERNAL_ACCOUNT: &str = "GOOGLE_EXTERNAL_ACCOUNT_JSON";
pub const GOOGLE_SERVICE_ACCOUNT: &str = "GOOGLE_SERVICE_ACCOUNT_JSON";
pub const GOOGLE: CredentialSets = CredentialSets(&[&[GOOGLE_SERVICE_ACCOUNT], &[GOOGLE_EXTERNAL_ACCOUNT]]);

pub const HOSTINGER: CredentialSets = CredentialSets(&[&["HOSTINGER_API_TOKEN"]]);

pub const INCUS: CredentialSets = CredentialSets(&[&["INCUS_CLIENT_IDENTITY"]]);
pub const INCUS_SERVER_CA: &str = "INCUS_SERVER_CA";

pub const NETBIRD: CredentialSets = CredentialSets(&[&["NETBIRD_TOKEN"]]);

pub const POSTGRES: CredentialSets = CredentialSets(&[&["PGPASSWORD"]]);

pub const S3: CredentialSets = CredentialSets(&[&["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"]]);
pub const S3_SESSION_TOKEN: &str = "S3_SESSION_TOKEN";

pub const TAILSCALE: CredentialSets = CredentialSets(&[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]]);

pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";
const APP_VARIABLE_PREFIX: &str = "ZIRBANA_APP_";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Secret {
    Named(VariableName),
    Credential { scope: Option<VariableName>, sets: CredentialSets },
}

impl Secret {
    #[must_use]
    pub fn credential(scope: Option<&VariableName>, sets: CredentialSets) -> Self { Self::Credential { scope: scope.cloned(), sets } }

    pub(crate) fn of_capacity(capacity: &Capacity, scope: Option<&VariableName>) -> Option<Self> {
        let sets = match capacity {
            Capacity::Ssh(_) | Capacity::Incus(incus::Machine { endpoint: incus::Endpoint::Unix(_), .. }) => return None,
            Capacity::Aws(_) => AWS,
            Capacity::Azure(_) => AZURE,
            Capacity::Digitalocean(_) => DIGITALOCEAN,
            Capacity::Google(_) => GOOGLE,
            Capacity::Hostinger(_) => HOSTINGER,
            Capacity::Incus(_) => INCUS,
        };
        Some(Self::credential(scope.or(capacity.credential_scope()), sets))
    }

    pub(crate) fn of_zone(zone: &DnsZone) -> Option<Self> {
        let sets = match zone {
            DnsZone::External { .. } => return None,
            DnsZone::Aws(_) => AWS,
            DnsZone::Azure(_) => AZURE,
            DnsZone::Cloudflare(_) => CLOUDFLARE,
            DnsZone::Digitalocean(_) => DIGITALOCEAN,
            DnsZone::Google(_) => GOOGLE,
        };
        Some(Self::credential(zone.credential_scope(), sets))
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> { self.groups().flatten() }

    pub fn satisfied_by(&self, held: impl Fn(&str) -> bool) -> bool { self.groups().any(|mut group| group.all(|name| held(&name))) }

    pub(crate) fn ambient_capable(&self) -> bool { matches!(self, Self::Credential { scope: None, sets } if [AWS, AZURE, GOOGLE].contains(sets)) }

    pub(crate) fn ancillary_variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        const ANCILLARY: [(CredentialSets, &str); 5] = [(AWS, AWS_SESSION_TOKEN), (AZURE, AZURE_AUTHORITY_HOST), (R2, R2_SESSION_TOKEN), (INCUS, INCUS_SERVER_CA), (S3, S3_SESSION_TOKEN)];
        match self {
            Self::Credential { scope, sets } => ANCILLARY.into_iter().find(|(provider, _)| sets == provider).map(|(_, variable)| credential_variable(scope.as_ref(), variable)),
            Self::Named(_) => None,
        }
        .into_iter()
    }

    fn groups(&self) -> impl Iterator<Item = impl Iterator<Item = Cow<'_, str>>> {
        let (name, scope, sets) = match self {
            Self::Named(name) => (Some(name), None, CredentialSets(&[])),
            Self::Credential { scope, sets } => (None, scope.as_ref(), *sets),
        };
        let groups = sets.iter().map(move |set| Either::Right(set.iter().map(move |key| credential_variable(scope, key))));
        name.into_iter().map(|name| Either::Left(iter::once(Cow::Borrowed(name.as_ref())))).chain(groups)
    }
}

impl From<&Store> for Secret {
    fn from(store: &Store) -> Self {
        let sets = match store {
            Store::Aws(_) => AWS,
            Store::Azure(_) => AZURE,
            Store::Backblaze(_) => BACKBLAZE,
            Store::Cloudflare(_) => R2,
            Store::Compatible(_) => S3,
            Store::Google(_) => GOOGLE,
            Store::Postgres(_) => POSTGRES,
        };
        Self::credential(store.credential_scope(), sets)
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
            HostedService::CloudflareR2 {} => R2,
            HostedService::DopplerProject {} => DOPPLER,
        };
        Self::credential(offering.credential_scope(), sets)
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
    fn from(provider: &Provider) -> Self {
        let sets = match provider {
            Provider::Aws { .. } => AWS,
            Provider::Azure { .. } => AZURE,
            Provider::Digitalocean { .. } => DIGITALOCEAN,
            Provider::Google { .. } => GOOGLE,
        };
        Self::credential(provider.credential_scope(), sets)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "secret `{name}`"),
            Self::Credential { .. } =>
                write!(f, "credential {}", self.groups().format_with(", or ", |set, write_set| write_set(&set.format_with(" with ", |name, write_name| write_name(&format_args!("`{name}`")))))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn credential_variable<'variable>(scope: Option<&VariableName>, name: &'variable str) -> Cow<'variable, str> {
    scope.map_or(Cow::Borrowed(name), |scope| Cow::Owned(format!("{scope}_{name}")))
}

pub(crate) fn app_variable(app: &Id<{ Kind::App }>, key: &Key) -> VariableName {
    variable(format!("{APP_VARIABLE_PREFIX}{}__{}", AsShoutySnakeCase(app.name().as_ref()), AsShoutySnakeCase(key.as_ref())))
}

pub(crate) fn is_app_variable(name: &OsStr) -> bool { name.as_encoded_bytes().starts_with(APP_VARIABLE_PREFIX.as_bytes()) }

pub(crate) fn machine_variable(machine: &Id<{ Kind::Machine }>) -> VariableName { variable(format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.name().as_ref()))) }

#[expect(clippy::expect_used, reason = "A name or key in upper snake case after `ZIRBANA_` is a variable name")]
fn variable(text: String) -> VariableName { VariableName::try_new(text).expect("a variable name") }
