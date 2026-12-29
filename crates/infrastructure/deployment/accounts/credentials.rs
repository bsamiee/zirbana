use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;

use heck::AsShoutySnakeCase;
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::names::{Key, VariableName};
use zirbana::network::{Mesh, Provider};
use zirbana::provider::{DnsZone, Store, incus};
use zirbana::reference::{Id, Kind};

use super::Secrets;
use super::providers::Place;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const AWS: CredentialSets = CredentialSets {
    any: &[Login::AccessKey(["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]), Login::WebIdentity(["AWS_ROLE_ARN", "AWS_WEB_IDENTITY_TOKEN_FILE"])],
    beside: Some("AWS_SESSION_TOKEN"),
    ambient: true,
};

const AZURE_CLIENT: &str = "AZURE_CLIENT_ID";
const AZURE_TENANT: &str = "AZURE_TENANT_ID";
pub(super) const AZURE_AUDIENCE: &str = "AZURE_OIDC_AUDIENCE";
pub(super) const AZURE: CredentialSets = CredentialSets {
    any: &[
        Login::Secret(["AZURE_ACCESS_TOKEN"]),
        Login::ClientSecret([AZURE_TENANT, AZURE_CLIENT, "AZURE_CLIENT_SECRET"]),
        Login::WorkloadIdentity([AZURE_TENANT, AZURE_CLIENT, "AZURE_FEDERATED_TOKEN_FILE"]),
        Login::GitHub(["AZURE_GITHUB_TENANT_ID", "AZURE_GITHUB_CLIENT_ID"]),
        Login::ManagedIdentity([AZURE_CLIENT]),
    ],
    beside: Some("AZURE_AUTHORITY_HOST"),
    ambient: true,
};

pub(super) const GOOGLE: CredentialSets =
    CredentialSets { any: &[Login::ServiceAccount(["GOOGLE_SERVICE_ACCOUNT_JSON"]), Login::ExternalAccount(["GOOGLE_EXTERNAL_ACCOUNT_JSON"])], ambient: true, .. };

const CLOUDFLARE_TOKEN: &str = "CLOUDFLARE_API_TOKEN";
const R2_ENDPOINT: &str = "R2_ENDPOINT";
const R2_ID: &str = "R2_ACCESS_KEY_ID";
const R2_SECRET: &str = "R2_SECRET_ACCESS_KEY";
pub(super) const CLOUDFLARE: CredentialSets = CredentialSets { any: &[Login::Secret([CLOUDFLARE_TOKEN])], .. };
pub(super) const R2: CredentialSets = CredentialSets { any: &[Login::R2([R2_ID, R2_SECRET, R2_ENDPOINT])], beside: Some("R2_SESSION_TOKEN"), .. };
pub(super) const R2_BUCKETS: CredentialSets = CredentialSets { any: &[Login::Buckets([CLOUDFLARE_TOKEN, R2_ID, R2_SECRET, R2_ENDPOINT])], ..R2 };

pub(super) const BACKBLAZE: CredentialSets = CredentialSets { any: &[Login::AccessKey(["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"])], .. };
pub(super) const DIGITALOCEAN: CredentialSets = CredentialSets { any: &[Login::Secret(["DIGITALOCEAN_TOKEN"]), Login::Secret(["DIGITALOCEAN_ACCESS_TOKEN"])], .. };
pub(super) const HOSTINGER: CredentialSets = CredentialSets { any: &[Login::Secret(["HOSTINGER_API_TOKEN"])], .. };
pub(super) const INCUS: CredentialSets = CredentialSets { any: &[Login::Secret(["INCUS_CLIENT_IDENTITY"])], beside: Some("INCUS_SERVER_CA"), .. };
pub(super) const NETBIRD: CredentialSets = CredentialSets { any: &[Login::Secret(["NETBIRD_TOKEN"])], .. };
pub(super) const POSTGRES: CredentialSets = CredentialSets { any: &[Login::Secret(["PGPASSWORD"])], .. };
pub(super) const S3: CredentialSets = CredentialSets { any: &[Login::AccessKey(["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"])], beside: Some("S3_SESSION_TOKEN"), .. };
pub(super) const SPACES: CredentialSets = CredentialSets { any: &[Login::AccessKey(["SPACES_KEY", "SPACES_SECRET"])], .. };
pub(super) const TAILSCALE: CredentialSets = CredentialSets { any: &[Login::Secret(["TAILSCALE_API_KEY"]), Login::OauthClient(["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"])], .. };

pub const DOPPLER_TOKEN: &str = "DOPPLER_TOKEN";
pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";
const APP_VARIABLE_PREFIX: &str = "ZIRBANA_APP_";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

macro_rules! logins {
    ($($kind:ident($count:literal)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub(super) enum Login<Value> {
            Ambient,
            $($kind([Value; $count])),+
        }

        impl<Value> Login<Value> {
            const fn required(&self) -> &[Value] {
                match self {
                    Self::Ambient => &[],
                    $(Self::$kind(names) => names),+
                }
            }
        }

        impl Login<&'static str> {
            fn read<Value>(self, value: impl Fn(&'static str) -> Option<Value>) -> Option<Login<Value>> {
                Some(match self {
                    Self::Ambient => Login::Ambient,
                    $(Self::$kind(names) => Login::$kind(names.try_map(value)?)),+
                })
            }
        }
    };
}

logins!(Secret(1), AccessKey(2), WebIdentity(2), ClientSecret(3), WorkloadIdentity(3), GitHub(2), ManagedIdentity(1), ServiceAccount(1), ExternalAccount(1), OauthClient(2), R2(3), Buckets(4));

impl<Value> Login<Value> {
    pub(super) fn secret(self) -> Option<Value> {
        let Self::Secret([value]) = self else { return None };
        Some(value)
    }

    fn optional(&self, sets: CredentialSets) -> impl Iterator<Item = &'static str> {
        let beside = sets.beside.filter(|_| !matches!(self, Self::WebIdentity(_)));
        beside.into_iter().chain(matches!(self, Self::GitHub(_)).then_some(AZURE_AUDIENCE))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialSets {
    any: &'static [Login<&'static str>],
    pub(super) beside: Option<&'static str> = None,
    ambient: bool = false,
}

impl CredentialSets {
    pub(super) fn first_complete<Value>(self, scope: Option<&VariableName>, value: impl Fn(&str) -> Option<Value>, allows_login: bool) -> Option<Login<Value>> {
        let read = |name| value(&credential_variable(scope, name));
        let absent_except = |allowed| self.any.iter().flat_map(Login::required).all(|&name| Some(name) == allowed || read(name).is_none());
        let complete = self.any.iter().find_map(|&login| {
            login.read(read).filter(|_| match login {
                Login::ManagedIdentity([client]) => absent_except(Some(client)),
                _ => true,
            })
        });
        complete.or_else(|| (self.ambient && allows_login && scope.is_none() && absent_except(None)).then_some(Login::Ambient))
    }
}

// --- [REQUIREMENTS]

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
        let sets = match zone {
            DnsZone::Cloudflare(_) => CLOUDFLARE,
            declared => Place::of_zone(declared)?.supplier().1,
        };
        Some(Self::credential(zone.credential_scope(), sets))
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        match self {
            Self::Named(name) => Either::Left(iter::once(Cow::Borrowed(name.as_ref()))),
            Self::Credential { scope, sets } => {
                let names = sets.any.iter().flat_map(move |login| login.required().iter().copied().chain(login.optional(*sets))).unique();
                Either::Right(names.map(move |name| credential_variable(scope.as_ref(), name)))
            }
        }
    }

    pub(crate) fn supplied(&self, held: &Secrets) -> Option<BTreeMap<String, String>> {
        let value = |(name, secret): (&String, &SecretString)| (name.clone(), secret.expose_secret().to_owned());
        match self {
            Self::Named(name) => Some(held.names.get_key_value(name.as_ref()).into_iter().map(value).collect()),
            Self::Credential { scope, sets } => {
                let read = |name: &str| held.names.get_key_value(name);
                match sets.first_complete(scope.as_ref(), read, held.is_ambient()) {
                    Some(Login::Ambient) => None,
                    Some(login) => {
                        let optional = login.optional(*sets).filter_map(|name| read(&credential_variable(scope.as_ref(), name)));
                        Some(login.required().iter().copied().chain(optional).map(value).collect())
                    }
                    None => Some(BTreeMap::new()),
                }
            }
        }
    }

    pub(crate) fn is_supplied(&self, held: impl Fn(&str) -> bool, allows_login: bool) -> bool {
        match self {
            Self::Named(name) => held(name.as_ref()),
            Self::Credential { scope, sets } => sets.first_complete(scope.as_ref(), |name| held(name).then_some(()), allows_login).is_some(),
        }
    }

    pub(crate) fn shares_login(&self, held: &Secrets, other: &VariableName) -> bool {
        let Self::Credential { scope, sets } = self else { return false };
        let login = |prefix| sets.first_complete(prefix, |name| held.names.get(name).map(ExposeSecret::expose_secret), false);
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
                let rows = sets.any.iter().format_with(", or ", |login, out| {
                    let names = login.required().iter().format_with(" with ", |name, field| field(&format_args!("`{}`", credential_variable(scope.as_ref(), name))));
                    match login {
                        Login::ManagedIdentity(_) => out(&format_args!("{names} alone")),
                        _ => out(&names),
                    }
                });
                write!(f, "credential {rows}")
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
