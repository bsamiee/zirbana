use core::fmt;
use std::borrow::Cow;
use std::ffi::OsStr;

use heck::AsShoutySnakeCase;
use itertools::Itertools;
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::names::{Key, VariableName};
use zirbana::network::{Mesh, Provider};
use zirbana::provider::{DnsZone, Store, incus};
use zirbana::reference::{Id, Kind};

use super::providers::Place;

// --- [VALUES] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialSets {
    any: &'static [&'static [&'static str]],
    beside: Option<&'static str> = None,
    ambient: bool = false,
}

impl CredentialSets {
    pub(super) fn iter(self) -> impl Iterator<Item = &'static [&'static str]> { self.any.iter().copied() }
}

pub const AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
pub const AWS_ROLE_ARN: &str = "AWS_ROLE_ARN";
pub const AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";
pub const AWS_SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";
pub const AWS_WEB_IDENTITY_TOKEN_FILE: &str = "AWS_WEB_IDENTITY_TOKEN_FILE";
pub const AWS: CredentialSets = CredentialSets { any: &[&[AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY], &[AWS_ROLE_ARN, AWS_WEB_IDENTITY_TOKEN_FILE]], beside: Some(AWS_SESSION_TOKEN), ambient: true };

pub const AZURE_AUTHORITY_HOST: &str = "AZURE_AUTHORITY_HOST";
pub const AZURE_ACCESS_TOKEN: &str = "AZURE_ACCESS_TOKEN";
pub const AZURE_CLIENT_ID: &str = "AZURE_CLIENT_ID";
pub const AZURE_CLIENT_SECRET: &str = "AZURE_CLIENT_SECRET";
pub const AZURE_FEDERATED_TOKEN_FILE: &str = "AZURE_FEDERATED_TOKEN_FILE";
pub const AZURE_TENANT_ID: &str = "AZURE_TENANT_ID";
pub const AZURE: CredentialSets = CredentialSets {
    any: &[&[AZURE_ACCESS_TOKEN], &[AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET], &[AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_FEDERATED_TOKEN_FILE], &[AZURE_CLIENT_ID]],
    beside: Some(AZURE_AUTHORITY_HOST),
    ambient: true,
};

pub const BACKBLAZE: CredentialSets = CredentialSets { any: &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]], .. };

pub const CLOUDFLARE: CredentialSets = CredentialSets { any: &[&["CLOUDFLARE_API_TOKEN"]], .. };
pub const R2: CredentialSets = CredentialSets { any: &[&["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT"]], beside: Some(R2_SESSION_TOKEN), .. };
pub const R2_BUCKETS: CredentialSets = CredentialSets { any: &[&["CLOUDFLARE_API_TOKEN", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT"]], ..R2 };
pub const R2_SESSION_TOKEN: &str = "R2_SESSION_TOKEN";

pub const DIGITALOCEAN: CredentialSets = CredentialSets { any: &[&["DIGITALOCEAN_TOKEN"], &["DIGITALOCEAN_ACCESS_TOKEN"]], .. };
pub const SPACES: CredentialSets = CredentialSets { any: &[&["SPACES_KEY", "SPACES_SECRET"]], .. };

pub const DOPPLER_TOKEN: &str = "DOPPLER_TOKEN";
pub const DOPPLER: CredentialSets = CredentialSets { any: &[&[DOPPLER_TOKEN]], .. };

pub const GOOGLE_EXTERNAL_ACCOUNT: &str = "GOOGLE_EXTERNAL_ACCOUNT_JSON";
pub const GOOGLE_SERVICE_ACCOUNT: &str = "GOOGLE_SERVICE_ACCOUNT_JSON";
pub const GOOGLE: CredentialSets = CredentialSets { any: &[&[GOOGLE_SERVICE_ACCOUNT], &[GOOGLE_EXTERNAL_ACCOUNT]], ambient: true, .. };

pub const HOSTINGER: CredentialSets = CredentialSets { any: &[&["HOSTINGER_API_TOKEN"]], .. };

pub const INCUS: CredentialSets = CredentialSets { any: &[&["INCUS_CLIENT_IDENTITY"]], beside: Some(INCUS_SERVER_CA), .. };
pub const INCUS_SERVER_CA: &str = "INCUS_SERVER_CA";

pub const NETBIRD: CredentialSets = CredentialSets { any: &[&["NETBIRD_TOKEN"]], .. };

pub const POSTGRES: CredentialSets = CredentialSets { any: &[&["PGPASSWORD"]], .. };

pub const S3: CredentialSets = CredentialSets { any: &[&["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"]], beside: Some(S3_SESSION_TOKEN), .. };
pub const S3_SESSION_TOKEN: &str = "S3_SESSION_TOKEN";

pub const TAILSCALE: CredentialSets = CredentialSets { any: &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]], .. };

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
        let place = Place::of_capacity(capacity, None).filter(|_| !matches!(capacity, Capacity::Incus(incus::Machine { endpoint: incus::Endpoint::Unix(_), .. })))?;
        Some(Self::credential(scope.or_else(|| capacity.credential_scope()), sets_of(&place)))
    }

    pub(crate) fn of_zone(zone: &DnsZone) -> Option<Self> {
        let sets = if matches!(zone, DnsZone::Cloudflare(_)) { CLOUDFLARE } else { sets_of(&Place::of_zone(zone)?) };
        Some(Self::credential(zone.credential_scope(), sets))
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> { self.sets().into_iter().flatten() }

    pub(crate) fn ancillary_variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        match self {
            Self::Named(_) => None,
            Self::Credential { scope, sets } => sets.beside.map(|name| credential_variable(scope.as_ref(), name)),
        }
        .into_iter()
    }

    pub(super) fn is_supplied(&self, held: impl Fn(&str) -> bool, allow_ambient: bool) -> bool {
        let is_ambient = allow_ambient && matches!(self, Self::Credential { scope: None, sets } if sets.ambient);
        self.sets().iter().any(|set| set.iter().all(|name| held(name))) || is_ambient && !self.variables().any(|name| held(&name))
    }

    fn sets(&self) -> Vec<Vec<Cow<'_, str>>> {
        match self {
            Self::Named(name) => vec![vec![Cow::Borrowed(name.as_ref())]],
            Self::Credential { scope, sets } => sets.iter().map(|set| set.iter().map(|name| credential_variable(scope.as_ref(), name)).collect()).collect(),
        }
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
            HostedService::CloudflareR2 {} => R2_BUCKETS,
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
    fn from(provider: &Provider) -> Self { Self::credential(provider.credential_scope(), sets_of(&provider.into())) }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "secret `{name}`"),
            Self::Credential { .. } => {
                let sets = self.sets();
                write!(f, "credential {}", sets.iter().format_with(", or ", |set, joined| joined(&set.iter().format_with(" with ", |name, out| out(&format_args!("`{name}`"))))))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn sets_of(place: &Place<'_>) -> CredentialSets {
    match place {
        Place::Aws { .. } => AWS,
        Place::Azure { .. } => AZURE,
        Place::Digitalocean { .. } => DIGITALOCEAN,
        Place::Google { .. } => GOOGLE,
        Place::Hostinger { .. } => HOSTINGER,
        Place::Incus { .. } => INCUS,
    }
}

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
