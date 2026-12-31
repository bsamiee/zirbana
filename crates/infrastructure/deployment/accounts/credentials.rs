use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use heck::AsShoutySnakeCase;
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use zirbana::hosting::HostedService;
use zirbana::names::VariableName;
use zirbana::provider::{ProviderLocation, ProviderScope, Store, incus::Endpoint};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Provider, ProviderError, aws, azure, cloudflare, digitalocean, github, google, hostinger, neon};
use zirbana_mesh_networks::tailscale;

use super::Secrets;

// --- [VALUES] --------------------------------------------------------------------------

pub const DOPPLER_TOKEN: &str = "DOPPLER_TOKEN";
pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CREDENTIAL_SETS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct CredentialSet {
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialSets(&'static [CredentialSet]);

impl CredentialSets {
    fn first_complete(self, is_ambient: bool, is_set: impl Fn(&'static str) -> bool) -> Option<&'static CredentialSet> {
        self.0.iter().find(|set| {
            let is_alone = || self.0.iter().flat_map(|other| other.required).filter(|name| !set.required.contains(name)).all(|name| !is_set(name));
            (is_ambient || !set.required.is_empty()) && set.required.iter().all(|name| is_set(name)) && (!self.is_part(set) || is_alone())
        })
    }

    fn is_part(self, set: &CredentialSet) -> bool { self.0.iter().any(|whole| whole.required.len() > set.required.len() && set.required.iter().all(|name| whole.required.contains(name))) }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Variables<'source> {
    source: &'source Secrets,
    prefix: Option<&'source VariableName>,
}

impl<'source> Variables<'source> {
    pub(super) const fn new(source: &'source Secrets, prefix: Option<&'source VariableName>) -> Self { Self { source, prefix } }

    fn get(self, name: &str) -> Option<&'source str> { self.source.names.get(credential_variable(self.prefix, name).as_ref()).map(SecretString::expose_secret) }

    fn first_complete(self, sets: CredentialSets) -> Option<&'static CredentialSet> { sets.first_complete(self.source.is_ambient() && self.prefix.is_none(), |name| self.get(name).is_some()) }

    fn values<const COUNT: usize>(self, set: &CredentialSet, names: [&'static str; COUNT]) -> Option<[&'source str; COUNT]> { names.try_map(|name| self.get(name)).filter(|_| *set.required == names) }
}

// --- [LOGINS]

pub(super) trait Login {
    type Access<'source>;

    const SETS: CredentialSets;

    fn open(variables: Variables<'_>) -> Option<Result<Self::Access<'_>, ProviderError>>;
}

macro_rules! logins {
    ($($login:ident for<$source:lifetime> $access:ty {
        $([$($value:ident = $name:literal),* $(; $($option:ident = $optional:literal),+)?] => $open:expr;)+
    })+) => {$(
        pub(super) struct $login;

        impl Login for $login {
            type Access<$source> = $access;

            const SETS: CredentialSets = CredentialSets(&[$(CredentialSet { required: &[$($name),*], optional: &[$($($optional),+)?] }),+]);

            fn open(variables: Variables<'_>) -> Option<Result<Self::Access<'_>, ProviderError>> {
                let set = variables.first_complete(Self::SETS)?;
                None$(.or_else(|| {
                    let [$($value),*] = variables.values(set, [$($name),*])?;
                    $(let [$($option),+] = [$($optional),+].map(|name| variables.get(name));)?
                    Some($open)
                }))+
            }
        }
    )+};
}

logins! {
    Aws for<'source> aws::Credential<'source> {
        [id = "AWS_ACCESS_KEY_ID", secret = "AWS_SECRET_ACCESS_KEY"; session_token = "AWS_SESSION_TOKEN"] => Ok(aws::Credential::Key(AccessKey { id, secret, session_token }));
        [role = "AWS_ROLE_ARN", token_file = "AWS_WEB_IDENTITY_TOKEN_FILE"] => Ok(aws::Credential::WebIdentity { role, token_file: Path::new(token_file) });
        [] => Ok(aws::Credential::Environment);
    }
    Azure for<'source> azure::Client {
        [token = "AZURE_ACCESS_TOKEN"; authority = "AZURE_AUTHORITY_HOST"] => azure::Client::connect(azure::Credential::AccessToken(token), authority);
        [tenant = "AZURE_TENANT_ID", client = "AZURE_CLIENT_ID", secret = "AZURE_CLIENT_SECRET"; authority = "AZURE_AUTHORITY_HOST"] =>
            azure::Client::connect(azure::Credential::ClientSecret { tenant, client, secret }, authority);
        [tenant = "AZURE_TENANT_ID", client = "AZURE_CLIENT_ID", token_file = "AZURE_FEDERATED_TOKEN_FILE"; authority = "AZURE_AUTHORITY_HOST"] =>
            azure::Client::connect(azure::Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) }, authority);
        [tenant = "AZURE_GITHUB_TENANT_ID", client = "AZURE_GITHUB_CLIENT_ID"; authority = "AZURE_AUTHORITY_HOST", audience = "AZURE_OIDC_AUDIENCE"] =>
            github::Identity::actions().and_then(|identity| azure::Client::connect(azure::Credential::GitHub { tenant, client, audience, identity: &identity }, authority));
        [client = "AZURE_CLIENT_ID"; authority = "AZURE_AUTHORITY_HOST"] => azure::Client::connect(azure::Credential::ManagedIdentity { client: Some(client) }, authority);
        [; authority = "AZURE_AUTHORITY_HOST"] => azure::Client::connect(azure::Credential::Environment, authority);
    }
    Backblaze for<'source> AccessKey<'source> {
        [id = "B2_APPLICATION_KEY_ID", secret = "B2_APPLICATION_KEY"] => Ok(AccessKey { id, secret, session_token: None });
    }
    Cloudflare for<'source> cloudflare::Client {
        [token = "CLOUDFLARE_API_TOKEN"] => cloudflare::Client::connect(token);
    }
    Digitalocean for<'source> digitalocean::Client {
        [token = "DIGITALOCEAN_TOKEN"] => digitalocean::Client::connect(token);
        [token = "DIGITALOCEAN_ACCESS_TOKEN"] => digitalocean::Client::connect(token);
    }
    Google for<'source> google::Client {
        [key = "GOOGLE_SERVICE_ACCOUNT_JSON"] => google::Client::connect(google::Credential::ServiceAccount(key));
        [source = "GOOGLE_EXTERNAL_ACCOUNT_JSON"] => google::Client::connect(google::Credential::ExternalAccount(source));
        [] => google::Client::connect(google::Credential::ApplicationDefault);
    }
    Hostinger for<'source> hostinger::Client {
        [token = "HOSTINGER_API_TOKEN"] => hostinger::Client::connect(token);
    }
    Incus for<'source> (&'source str, Option<&'source str>) {
        [identity = "INCUS_CLIENT_IDENTITY"; authority = "INCUS_SERVER_CA"] => Ok((identity, authority));
    }
    Neon for<'source> neon::Client {
        [key = "NEON_API_KEY"] => neon::Client::connect(key);
    }
    Netbird for<'source> &'source str {
        [token = "NETBIRD_TOKEN"] => Ok(token);
    }
    Postgres for<'source> &'source str {
        [password = "PGPASSWORD"] => Ok(password);
    }
    R2 for<'source> (&'source str, AccessKey<'source>) {
        [id = "R2_ACCESS_KEY_ID", secret = "R2_SECRET_ACCESS_KEY", endpoint = "R2_ENDPOINT"; session_token = "R2_SESSION_TOKEN"] =>
            Ok((endpoint, AccessKey { id, secret, session_token }));
    }
    R2Buckets for<'source> (cloudflare::Client, &'source str, AccessKey<'source>) {
        [token = "CLOUDFLARE_API_TOKEN", id = "R2_ACCESS_KEY_ID", secret = "R2_SECRET_ACCESS_KEY", endpoint = "R2_ENDPOINT"; session_token = "R2_SESSION_TOKEN"] =>
            cloudflare::Client::connect(token).map(|client| (client, endpoint, AccessKey { id, secret, session_token }));
    }
    S3 for<'source> AccessKey<'source> {
        [id = "S3_ACCESS_KEY_ID", secret = "S3_SECRET_ACCESS_KEY"; session_token = "S3_SESSION_TOKEN"] => Ok(AccessKey { id, secret, session_token });
    }
    Spaces for<'source> AccessKey<'source> {
        [id = "SPACES_KEY", secret = "SPACES_SECRET"] => Ok(AccessKey { id, secret, session_token: None });
    }
    Tailscale for<'source> tailscale::Client {
        [token = "TAILSCALE_API_KEY"] => tailscale::Client::connect(tailscale::Credential::AccessToken(token));
        [id = "TAILSCALE_OAUTH_CLIENT_ID", secret = "TAILSCALE_OAUTH_CLIENT_SECRET"] => tailscale::Client::connect(tailscale::Credential::OauthClient { id, secret });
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

    pub(crate) fn of(scope: ProviderScope<'_>) -> Option<Self> { supplier(scope.location).1.map(|sets| Self::credential(scope.credential, sets)) }

    pub(crate) fn of_service(service: &HostedService) -> Option<Self> {
        let scope = service.provider_scope();
        match service {
            HostedService::CloudflareR2 {} => Some(Self::credential(scope.credential, R2Buckets::SETS)),
            HostedService::DigitaloceanSpaces(_) => Some(Self::credential(scope.credential, Spaces::SETS)),
            HostedService::AwsObjectStorage(_)
            | HostedService::AwsRds(_)
            | HostedService::AzurePostgres(_)
            | HostedService::DigitaloceanPostgres(_)
            | HostedService::GoogleCloudSql(_)
            | HostedService::NeonPostgres(_) => Self::of(scope),
        }
    }

    pub(crate) fn for_store(store: &Store, scope: Option<&VariableName>) -> Self {
        let sets = match store {
            Store::Aws(_) => Aws::SETS,
            Store::Azure(_) => Azure::SETS,
            Store::Backblaze(_) => Backblaze::SETS,
            Store::Cloudflare(_) => R2::SETS,
            Store::Compatible(_) => S3::SETS,
            Store::Google(_) => Google::SETS,
            Store::Postgres(_) => Postgres::SETS,
        };
        Self::credential(scope, sets)
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        match self {
            Self::Named(name) => Either::Left(iter::once(Cow::Borrowed(name.as_ref()))),
            Self::Credential { scope, sets } => {
                let names = sets.0.iter().flat_map(|set| iter::chain(set.required, set.optional)).unique();
                Either::Right(names.map(move |name| credential_variable(scope.as_ref(), name)))
            }
        }
    }

    pub(crate) fn supplied(&self, source: &Secrets) -> Option<BTreeMap<String, String>> {
        let entry = |name: Cow<'_, str>| source.names.get(name.as_ref()).map(|secret| (name.into_owned(), secret.expose_secret().to_owned()));
        match self {
            Self::Named(name) => Some(entry(Cow::Borrowed(name.as_ref())).into_iter().collect()),
            Self::Credential { scope, sets } => match Variables::new(source, scope.as_ref()).first_complete(*sets) {
                Some(CredentialSet { required: [], .. }) => None,
                set => {
                    let names = set.into_iter().flat_map(|set| iter::chain(set.required, set.optional));
                    Some(names.filter_map(|name| entry(credential_variable(scope.as_ref(), name))).collect())
                }
            },
        }
    }

    pub(crate) fn is_supplied(&self, is_set: impl Fn(&str) -> bool, allows_login: bool) -> bool {
        match self {
            Self::Named(name) => is_set(name.as_ref()),
            Self::Credential { scope, sets } => sets.first_complete(allows_login && scope.is_none(), |name| is_set(&credential_variable(scope.as_ref(), name))).is_some(),
        }
    }

    pub(crate) fn shares_login(&self, source: &Secrets, other: &VariableName) -> bool {
        let Self::Credential { scope, sets } = self else { return false };
        let login = |prefix| {
            let variables = Variables::new(source, prefix);
            variables.first_complete(*sets).filter(|set| !set.required.is_empty()).map(|set| set.required.iter().map(|name| (name, variables.get(name))).collect::<Vec<_>>())
        };
        login(scope.as_ref()).zip(login(Some(other))).is_some_and(|(writer, deletion)| writer == deletion)
    }
}

impl From<&Store> for Secret {
    fn from(store: &Store) -> Self { Self::for_store(store, store.credential_scope()) }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "secret `{name}`"),
            Self::Credential { scope, sets } => {
                let stated = sets.0.iter().filter(|set| !set.required.is_empty());
                let rows = stated.format_with(", or ", |set, out| {
                    let names = set.required.iter().format_with(" with ", |name, field| field(&format_args!("`{}`", credential_variable(scope.as_ref(), name))));
                    out(&format_args!("{names}{}", if sets.is_part(set) { " alone" } else { "" }))
                });
                write!(f, "credential {rows}")
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn supplier(location: ProviderLocation<'_>) -> (Provider, Option<CredentialSets>) {
    match location {
        ProviderLocation::Aws { .. } => (Provider::Aws, Some(Aws::SETS)),
        ProviderLocation::Azure { .. } => (Provider::Azure, Some(Azure::SETS)),
        ProviderLocation::Cloudflare { .. } => (Provider::Cloudflare, Some(Cloudflare::SETS)),
        ProviderLocation::Digitalocean { .. } => (Provider::Digitalocean, Some(Digitalocean::SETS)),
        ProviderLocation::Google { .. } => (Provider::Google, Some(Google::SETS)),
        ProviderLocation::Hostinger { .. } => (Provider::Hostinger, Some(Hostinger::SETS)),
        ProviderLocation::Incus { endpoint: Endpoint::Unix(_), .. } => (Provider::Incus, None),
        ProviderLocation::Incus { endpoint: Endpoint::Https(_), .. } => (Provider::Incus, Some(Incus::SETS)),
        ProviderLocation::Neon { .. } => (Provider::Neon, Some(Neon::SETS)),
        ProviderLocation::Netbird { .. } => (Provider::Netbird, Some(Netbird::SETS)),
        ProviderLocation::Tailscale { .. } => (Provider::Tailscale, Some(Tailscale::SETS)),
    }
}

fn credential_variable<'variable>(scope: Option<&VariableName>, name: &'variable str) -> Cow<'variable, str> { scope.map_or(Cow::Borrowed(name), |scope| Cow::Owned(format!("{scope}_{name}"))) }

pub(crate) fn is_app_variable(name: &OsStr) -> bool { name.as_encoded_bytes().starts_with(VariableName::APP_PREFIX.as_bytes()) }

pub(crate) fn machine_variable(machine: &Id<{ Kind::Machine }>) -> VariableName { variable(format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.name().as_ref()))) }

pub(crate) fn token_variable(cluster: &Id<{ Kind::Cluster }>) -> VariableName { variable(format!("ZIRBANA_CLUSTER_{}_TOKEN", AsShoutySnakeCase(cluster.name().as_ref()))) }

pub(crate) fn cluster_variable(cluster: &Id<{ Kind::Cluster }>) -> VariableName { variable(format!("ZIRBANA_CLUSTER_{}_KUBECONFIG", AsShoutySnakeCase(cluster.name().as_ref()))) }

#[expect(clippy::expect_used, reason = "A name or key in upper snake case after `ZIRBANA_` is a variable name")]
fn variable(text: String) -> VariableName { VariableName::try_new(text).expect("a variable name") }
