use core::{num::NonZero, ops::Deref};
use std::borrow::Cow;

use ipnet::IpNet;
use schemars::JsonSchema;
use serde::Serialize;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::errors::InvalidValue;
use crate::names::{Endpoint, UserName, VariableName, redacted_url, text};
use crate::reference::{Kind, Origin, ResourceOptions, ZoneId};
use crate::schema::{builder, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod aws;
pub mod azure;
pub mod cloudflare;
pub mod digitalocean;
pub mod google;
pub mod hostinger;
pub mod incus;
pub mod neon;

// --- [TYPES] ---------------------------------------------------------------------------

text! {
    ProviderName(
        withheld "a name or ID as the provider writes it, such as `eu-west-1`: not empty, with no space at either end",
        r"[^\s\x00-\x1F\x7F](?:[^\x00-\x1F\x7F]*[^\s\x00-\x1F\x7F])?"
    );
}

crate::Rewrite! { ProviderName }

impl Deref for ProviderName {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

// --- [OFFERINGS]

#[record(Copy, PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[serde(expecting = "expected an IPv4 range or `runner`")]
#[schemars(description = "An IPv4 range, or `runner` for the public address of the computer that applies.")]
pub enum Admission {
    #[display("`runner`")]
    Runner,
    #[serde(untagged)]
    #[display("{_0}")]
    #[from]
    Range(IpNet),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Offering<'machine> {
    pub(crate) scope: ProviderScope<'machine>,
    pub(crate) launches: bool,
    pub(crate) lacks: Option<&'static str> = None,
    pub(crate) login: Login = Login::Any,
    pub(crate) unattached: bool = false,
    pub(crate) subnet: Option<&'machine str> = None,
    pub(crate) private: bool = false,
    pub(crate) assets: &'static [Kind] = &[Kind::Disk, Kind::Snapshot, Kind::Address, Kind::Image],
    pub(crate) options: &'static [AssetOption] = &[],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Login {
    Any,
    Root,
    Stated,
    Unprivileged,
}

impl Login {
    pub(crate) fn refused(self, user: Option<&UserName>) -> Option<Cow<'static, str>> {
        let is_root = user.is_none_or(|user| *user == UserName::default());
        match self {
            Self::Root => (!is_root).then_some("launches with `root` alone. Another login needs a post-install script in the order that creates it".into()),
            Self::Stated if user.is_none() => Some("needs the login its image or launch supplies, such as `ubuntu`".into()),
            Self::Unprivileged if is_root => Some("needs a login other than `root`, such as `deploy`, as a new server of this provider accepts no `root`".into()),
            Self::Any | Self::Stated | Self::Unprivileged => match user? {
                user if !user.is_portable() => Some("needs a login that `useradd` of every distribution creates: up to 32 ASCII letters, digits, `.`, `_` and `-`, with no `-` first".into()),
                user if user.is_service_account() =>
                    Some(format!("takes no login as `{user}`, an account that images have for a service. State a name of your own in its place, such as `deploy`").into()),
                _ => None,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum AssetOption {
    #[display("a resource group")]
    ResourceGroup,
    #[display("a disk kind")]
    DiskKind,
    #[display("a storage pool")]
    StoragePool,
    #[display("a device name")]
    Device,
    #[display("a LUN")]
    Lun,
    #[display("a network interface")]
    Interface,
    #[display("the IPv6 family")]
    Ipv6,
}

// --- [LOCATIONS]

#[expect(clippy::module_name_repetitions, reason = "`Scope` alone is a trait of accounts where readers import both")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProviderScope<'machine> {
    pub credential: Option<&'machine VariableName>,
    pub location: ProviderLocation<'machine>,
}

impl ProviderScope<'_> {
    #[must_use]
    pub fn shares_region(self, other: Self) -> bool {
        self.credential == other.credential
            && match (self.location, other.location) {
                (ProviderLocation::Aws { region, .. }, ProviderLocation::Aws { region: other, .. }) => region == other,
                (ProviderLocation::Azure { subscription, region, .. }, ProviderLocation::Azure { subscription: account, region: other, .. }) =>
                    subscription.eq_ignore_ascii_case(account) && region.eq_ignore_ascii_case(other),
                (ProviderLocation::Digitalocean { region }, ProviderLocation::Digitalocean { region: other }) => region.zip(other).is_none_or(|(region, other)| region == other),
                (ProviderLocation::Google { project, .. }, ProviderLocation::Google { project: other, .. }) => project == other,
                (ProviderLocation::Hostinger { data_center }, ProviderLocation::Hostinger { data_center: other }) => data_center.zip(other).is_none_or(|(center, other)| center == other),
                (ProviderLocation::Incus { .. }, ProviderLocation::Incus { .. }) => self.location == other.location,
                _ => false,
            }
    }
}

#[expect(clippy::module_name_repetitions, reason = "`Location` alone names no supplier where readers import it")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProviderLocation<'machine> {
    Aws { region: &'machine str, zone: Option<&'machine str> },
    Azure { subscription: &'machine str, region: &'machine str, zone: Option<&'machine str> },
    Digitalocean { region: Option<&'machine str> },
    Google { project: &'machine str, zone: Option<&'machine str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'machine incus::Endpoint, project: &'machine str },
}

impl<'machine> ProviderLocation<'machine> {
    #[must_use]
    pub const fn zone(self) -> Option<&'machine str> {
        match self {
            Self::Aws { zone, .. } | Self::Azure { zone, .. } | Self::Google { zone, .. } => zone,
            Self::Digitalocean { .. } | Self::Hostinger { .. } | Self::Incus { .. } => None,
        }
    }
}

// --- [STORES]

#[record(derive_more::Display, derive_more::From)]
#[schemars(description = "Existing store for remote state or backups.")]
pub enum Store {
    #[serde(rename = "aws.s3")]
    #[schemars(description = "An existing Amazon S3 bucket.", transform = builder(&["bucket"]))]
    #[display("Amazon S3 bucket `{}`", _0.bucket)]
    #[from]
    Aws(aws::S3),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.", transform = builder(&["bucket"]))]
    #[display("Cloudflare R2 bucket `{}`", _0.bucket)]
    Cloudflare(AccountBucket),
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.", transform = builder(&["bucket"]))]
    #[display("Backblaze B2 bucket `{}`", _0.bucket)]
    Backblaze(AccountBucket),
    #[serde(rename = "google.storage")]
    #[schemars(description = "Existing Google Cloud Storage bucket.", transform = builder(&["bucket"]))]
    #[display("Google Cloud Storage bucket `{}`", _0.bucket)]
    Google(AccountBucket),
    #[serde(rename = "azure.blob")]
    #[schemars(description = "Existing Azure Blob Storage container.", transform = builder(&["account", "container"]))]
    #[display("Azure Blob Storage container `{}/{}`", _0.account, _0.container)]
    #[from]
    Azure(azure::Blob),
    #[serde(rename = "s3Compatible")]
    #[schemars(description = "Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.", transform = builder(&["bucket"]))]
    #[display("bucket `{}` of {}", _0.bucket, _0.endpoint)]
    #[from]
    Compatible(CompatibleBucket),
    #[serde(rename = "postgresStore")]
    #[schemars(description = "Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.", transform = builder(&["url"]))]
    #[display("PostgreSQL database `{}`", redacted_url(_0.url.as_ref()))]
    #[from]
    Postgres(PostgresStore),
}

impl Store {
    #[must_use]
    pub fn supports_conditional_writes(&self) -> bool { self.service() != Some(Service::Backblaze) }

    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Aws(aws::S3 { bucket, .. })
            | Self::Cloudflare(AccountBucket { bucket, .. })
            | Self::Backblaze(AccountBucket { bucket, .. })
            | Self::Google(AccountBucket { bucket, .. })
            | Self::Compatible(CompatibleBucket { bucket, .. })
            | Self::Azure(azure::Blob { container: bucket, .. }) => bucket,
            Self::Postgres(PostgresStore { url, .. }) => url.database(),
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Aws(aws::S3 { credential, .. })
            | Self::Cloudflare(AccountBucket { credential, .. })
            | Self::Backblaze(AccountBucket { credential, .. })
            | Self::Google(AccountBucket { credential, .. })
            | Self::Compatible(CompatibleBucket { credential, .. })
            | Self::Azure(azure::Blob { credential, .. })
            | Self::Postgres(PostgresStore { credential, .. }) => credential.as_ref(),
        }
    }

    #[must_use]
    pub fn shares_bucket(&self, other: &Self) -> bool {
        let is_one_service = match (self.service(), other.service()) {
            (Some(Service::Cloudflare(account)), Some(Service::Cloudflare(owner))) => account.zip(owner).is_none_or(|(account, owner)| account == owner),
            (Some(Service::Azure(account)), Some(Service::Azure(owner))) => account.eq_ignore_ascii_case(owner),
            (Some(service), Some(held)) => service == held,
            (None, _) | (_, None) => false,
        };
        is_one_service && self.name() == other.name()
    }

    fn service(&self) -> Option<Service<'_>> {
        match self {
            Self::Aws(_) => Some(Service::Amazon),
            Self::Cloudflare(_) => Some(Service::Cloudflare(None)),
            Self::Backblaze(_) => Some(Service::Backblaze),
            Self::Google(_) => Some(Service::Google),
            Self::Azure(blob) => Some(Service::Azure(&blob.account)),
            Self::Compatible(store) => Some(store.service()),
            Self::Postgres(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service<'store> {
    Amazon,
    Backblaze,
    Google,
    Azure(&'store str),
    Cloudflare(Option<&'store str>),
    Server { host: &'store str, port: Option<u16>, path: &'store str },
}

#[record]
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: ProviderName,
    #[schemars(description = "URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Region that signs the requests, as the store documents it.")]
    pub region: ProviderName,
    #[schemars(description = "Credential variable prefix for the S3-compatible store.")]
    pub credential: Option<VariableName> = None,
}

impl CompatibleBucket {
    fn service(&self) -> Service<'_> {
        let (url, bucket): (&Url, &str) = (self.endpoint.as_ref(), &self.bucket);
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        let host = host.strip_prefix(bucket).and_then(|server| server.strip_prefix('.')).unwrap_or(host);
        let path = url.path().trim_matches('/');
        let path = path.strip_suffix(bucket).filter(|above| above.is_empty() || above.ends_with('/')).unwrap_or(path).trim_end_matches('/');
        let above = |domain: &str| host.strip_suffix(domain).filter(|above| above.is_empty() || above.ends_with('.'));
        let global = [("amazonaws.com", Service::Amazon), ("amazonaws.com.cn", Service::Amazon), ("backblazeb2.com", Service::Backblaze), ("storage.googleapis.com", Service::Google)];
        let global = global.into_iter().find(|(domain, _)| above(domain).is_some()).map(|(_, service)| service);
        let account = || above("r2.cloudflarestorage.com").map(|account| Service::Cloudflare(Some(account)));
        global.or_else(account).unwrap_or(Service::Server { host, port: url.port(), path })
    }
}

#[record]
#[schemars(description = "Existing bucket located by name in the provider account.")]
pub struct AccountBucket {
    #[schemars(description = "Provider-assigned bucket name.")]
    pub bucket: ProviderName,
    #[schemars(description = "Credential variable prefix for the bucket's account.")]
    pub credential: Option<VariableName> = None,
}

#[record]
pub struct PostgresStore {
    pub url: DatabaseUrl,
    #[schemars(description = "Credential variable prefix for the login's password.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, crate::Rewrite)]
#[schemars(with = "String", description = "PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`.")]
pub struct DatabaseUrl(Url);

impl DatabaseUrl {
    #[must_use]
    pub fn database(&self) -> &str { self.0.path().trim_start_matches('/') }
}

impl AsRef<Url> for DatabaseUrl {
    fn as_ref(&self) -> &Url { &self.0 }
}

impl core::str::FromStr for DatabaseUrl {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const EXPECTED: &str = "a PostgreSQL URI such as `postgresql://zirbana@state.internal/deployments`, with its password in the variable `PGPASSWORD`";
        let url = Self(Url::parse(text).map_err(|reason| InvalidValue::withheld(format!("{EXPECTED} ({reason})")))?);
        let is_open = url.0.password().is_none() && url.0.query_pairs().all(|(name, _)| !["pass", "secret", "scram"].iter().any(|word| name.to_ascii_lowercase().contains(word)));
        let is_located = matches!(url.0.scheme(), "postgres" | "postgresql") && url.0.has_host() && !url.database().is_empty();
        (is_open && is_located).then_some(url).ok_or_else(|| InvalidValue::withheld(EXPECTED))
    }
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Regional hosted object storage configuration for app buckets.")]
pub struct ObjectStorage {
    #[schemars(description = "Provider region for the bucket.")]
    pub region: ProviderName,
    #[schemars(description = "Credential variable prefix for the provider account.")]
    pub credential: Option<VariableName> = None,
}

// --- [DNS]

macro_rules! zones {
    (External = $external:tt, $observed:tt; $($provider:ident($at:ty) = $tag:tt, $description:tt;)+) => {
        #[record(PartialOrd, Ord, derive_more::From)]
        #[schemars(description = "DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain.")]
        #[schemars(rename = "Zone")]
        pub enum DnsZone {
            $(
                #[serde(rename = $tag)]
                #[schemars(description = $description, transform = builder(&["id"]))]
                $provider(Zone<$at>),
            )+
            #[serde(rename = $external)]
            #[schemars(description = $observed, transform = builder(&["id"]))]
            #[from(skip)]
            External { id: ZoneId },
        }

        impl DnsZone {
            #[must_use]
            pub fn observing(&self) -> Self {
                match self {
                    $(Self::$provider(zone) => Self::$provider(Zone { origin: zone.origin.observing(), options: ResourceOptions { .. }, ..zone.clone() }),)+
                    Self::External { .. } => self.clone(),
                }
            }

            #[must_use]
            pub const fn id(&self) -> &ZoneId {
                match self {
                    $(Self::$provider(Zone { id, .. }))|+ | Self::External { id } => id,
                }
            }

            #[must_use]
            pub const fn credential_scope(&self) -> Option<&VariableName> {
                match self {
                    $(Self::$provider(Zone { credential, .. }))|+ => credential.as_ref(),
                    Self::External { .. } => None,
                }
            }

            #[must_use]
            pub const fn managed(&self) -> Option<(&Origin, &ResourceOptions)> {
                match self {
                    $(Self::$provider(Zone { origin, options, .. }))|+ => Some((origin, options)),
                    Self::External { .. } => None,
                }
            }

            pub(crate) const fn tag(&self) -> &'static str {
                match self {
                    $(Self::$provider(_) => $tag,)+
                    Self::External { .. } => $external,
                }
            }
        }
    };
}

zones! {
    External = "externalZone", "Domain managed outside the engine. DNS records are observed through DNS queries.";
    Cloudflare(cloudflare::Zone) = "cloudflare.zone", "Cloudflare zone located by exact domain and optional account.";
    Digitalocean(digitalocean::Zone) = "digitalocean.zone", "DigitalOcean DNS zone in the account selected by the credentials.";
    Aws(aws::Zone) = "aws.route53", "Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain.";
    Google(google::Zone) = "google.dns", "Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.";
    Azure(azure::Zone) = "azure.dns", "A public Azure DNS zone in its subscription and resource group.";
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "{At}")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Zone<At = ()> {
    pub id: ZoneId,
    #[serde(flatten)]
    pub at: At,
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}
