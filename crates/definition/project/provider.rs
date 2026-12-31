use core::{num::NonZero, ops::Deref};
use std::borrow::Cow;

use ipnet::IpNet;
use schemars::JsonSchema;
use serde::Serialize;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::errors::InvalidValue;
use crate::names::{Endpoint, HttpsEndpoint, UserName, VariableName, redacted_url, text};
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
    pub(crate) launch: Option<LaunchTerms<'machine>>,
    pub(crate) boot: BootDiskOption,
    pub(crate) assets: &'static [Kind] = &[Kind::Disk, Kind::Snapshot, Kind::Address, Kind::Image],
    pub(crate) options: &'static [AssetOption] = &[],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LaunchTerms<'machine> {
    pub(crate) lacks: Option<&'static str> = None,
    pub(crate) login: Login = Login::Any,
    pub(crate) attachment: Attachment<'machine> = Attachment::Default,
    pub(crate) private: Option<bool> = Some(false),
    pub(crate) withheld: Option<&'static str> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumTryAs)]
pub(crate) enum Attachment<'machine> {
    Default,
    Interface,
    Missing,
    Network(&'machine str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub(crate) enum BootDiskOption {
    #[display("the provider fixes the boot disk from the machine size")]
    Nothing,
    #[display("the Incus storage pool fixes the boot disk type")]
    Size,
    #[display("Azure fixes the IOPS and throughput of a boot disk from its type")]
    Kind,
    Speed,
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

// --- [SCOPES]

#[expect(clippy::module_name_repetitions, reason = "`Scope` alone is a trait of accounts where readers import both")]
#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProviderScope<'declared> {
    pub credential: Option<&'declared VariableName>,
    pub account: ProviderAccount<'declared>,
    pub region: Option<&'declared str> = None,
    pub zone: Option<&'declared str> = None,
    pub placement: Option<&'declared str> = None,
}

impl ProviderScope<'_> {
    pub const fn without_placement(self) -> Self { Self { placement: None, ..self } }

    pub fn shares_place(self, other: Self) -> bool { self.shares_region(other) && self.zone.zip(other.zone).is_none_or(|(zone, other)| zone == other) && self.placement == other.placement }

    pub fn shares_region(self, other: Self) -> bool {
        let is_one_account = match (self.account, other.account) {
            (ProviderAccount::Cloudflare { account }, ProviderAccount::Cloudflare { account: other })
            | (ProviderAccount::Neon { organization: account }, ProviderAccount::Neon { organization: other }) => account.zip(other).is_none_or(|(account, other)| account == other),
            (ProviderAccount::Hostinger { data_center }, ProviderAccount::Hostinger { data_center: other }) => data_center.zip(other).is_none_or(|(center, other)| center == other),
            (account, other) => account == other,
        };
        is_one_account && self.credential == other.credential && self.region.zip(other.region).is_none_or(|(region, other)| region == other)
    }
}

#[expect(clippy::module_name_repetitions, reason = "`Account` alone is the client of a supplier where readers import both")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProviderAccount<'declared> {
    Aws,
    Azure { subscription: &'declared str },
    Cloudflare { account: Option<&'declared str> },
    Digitalocean,
    Google { project: &'declared str },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'declared incus::Endpoint, project: &'declared str },
    Neon { organization: Option<&'declared str> },
    Netbird { endpoint: &'declared HttpsEndpoint },
    Tailscale { tailnet: &'declared str },
}

impl<'declared> ProviderAccount<'declared> {
    pub(crate) const fn scope(self, credential: Option<&'declared VariableName>, region: Option<&'declared str>) -> ProviderScope<'declared> { ProviderScope { credential, account: self, region, .. } }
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
    pub fn supports_conditional_writes(&self) -> bool { self.place().service != Some(Service::Backblaze) }

    pub fn name(&self) -> &str { self.place().name }

    pub fn credential_scope(&self) -> Option<&VariableName> { self.place().credential }

    pub fn shares_bucket(&self, other: &Self) -> bool {
        let (own, other) = (self.place(), other.place());
        let is_one_account = own.account.zip(other.account).is_none_or(|(account, other)| account == other);
        own.service.is_some() && (own.service, own.name) == (other.service, other.name) && is_one_account
    }

    fn place(&self) -> Place<'_> {
        match self {
            Self::Aws(aws::S3 { bucket, credential, .. }) => Place { service: Some(Service::Amazon), name: bucket, credential: credential.as_ref(), .. },
            Self::Cloudflare(AccountBucket { bucket, credential }) => Place { service: Some(Service::Cloudflare), name: bucket, credential: credential.as_ref(), .. },
            Self::Backblaze(AccountBucket { bucket, credential }) => Place { service: Some(Service::Backblaze), name: bucket, credential: credential.as_ref(), .. },
            Self::Google(AccountBucket { bucket, credential }) => Place { service: Some(Service::Google), name: bucket, credential: credential.as_ref(), .. },
            Self::Azure(azure::Blob { account, container, credential }) => Place { service: Some(Service::Azure), account: Some(account), name: container, credential: credential.as_ref() },
            Self::Compatible(store) => store.place(),
            Self::Postgres(PostgresStore { url, credential }) => Place { service: None, name: url.database(), credential: credential.as_ref(), .. },
        }
    }
}

struct Place<'store> {
    service: Option<Service<'store>>,
    account: Option<&'store str> = None,
    name: &'store str,
    credential: Option<&'store VariableName>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service<'store> {
    Amazon,
    Azure,
    Backblaze,
    Cloudflare,
    Google,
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
    fn place(&self) -> Place<'_> {
        let (url, bucket): (&Url, &str) = (self.endpoint.as_ref(), &self.bucket);
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        let host = host.strip_prefix(bucket).and_then(|server| server.strip_prefix('.')).unwrap_or(host);
        let path = url.path().trim_matches('/');
        let path = path.strip_suffix(bucket).filter(|above| above.is_empty() || above.ends_with('/')).unwrap_or(path).trim_end_matches('/');
        let above = |domain: &str| host.strip_suffix(domain).filter(|above| above.is_empty() || above.ends_with('.'));
        let suppliers = [
            ("amazonaws.com", Service::Amazon),
            ("amazonaws.com.cn", Service::Amazon),
            ("backblazeb2.com", Service::Backblaze),
            ("r2.cloudflarestorage.com", Service::Cloudflare),
            ("storage.googleapis.com", Service::Google),
        ];
        let supplier = suppliers.into_iter().find_map(|(domain, service)| Some((service, above(domain)?)));
        let (service, account) = supplier.unwrap_or((Service::Server { host, port: url.port(), path }, host));
        Place { service: Some(service), account: (service == Service::Cloudflare).then_some(account), name: bucket, credential: self.credential.as_ref() }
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
            pub fn observing(&self) -> Self {
                match self {
                    $(Self::$provider(zone) => Self::$provider(Zone { origin: zone.origin.observing(), options: ResourceOptions { .. }, ..zone.clone() }),)+
                    Self::External { .. } => self.clone(),
                }
            }

            pub const fn id(&self) -> &ZoneId {
                match self {
                    $(Self::$provider(Zone { id, .. }))|+ | Self::External { id } => id,
                }
            }

            pub const fn managed(&self) -> Option<(&Origin, &ResourceOptions)> {
                match self {
                    $(Self::$provider(Zone { origin, options, .. }))|+ => Some((origin, options)),
                    Self::External { .. } => None,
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

impl DnsZone {
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        Some(match self {
            Self::External { .. } => return None,
            Self::Aws(Zone { at, credential, .. }) => ProviderAccount::Aws.scope(credential.as_ref(), Some(at.region.as_deref().unwrap_or("us-east-1"))),
            Self::Azure(Zone { at: azure::Zone { subscription, resource_group }, credential, .. }) =>
                ProviderScope { placement: Some(resource_group), ..ProviderAccount::Azure { subscription }.scope(credential.as_ref(), None) },
            Self::Cloudflare(Zone { at, credential, .. }) => ProviderAccount::Cloudflare { account: at.account.as_deref() }.scope(credential.as_ref(), None),
            Self::Digitalocean(Zone { credential, .. }) => ProviderAccount::Digitalocean.scope(credential.as_ref(), None),
            Self::Google(Zone { at, credential, .. }) => ProviderAccount::Google { project: &at.project }.scope(credential.as_ref(), None),
        })
    }
}

#[record(managed, PartialOrd, Ord)]
#[schemars(rename = "{At}")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Zone<At = ()> {
    pub id: ZoneId,
    #[serde(flatten)]
    pub at: At,
    pub credential: Option<VariableName> = None,
}
