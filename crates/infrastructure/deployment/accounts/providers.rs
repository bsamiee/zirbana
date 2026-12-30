use core::{fmt, num::NonZero};
use std::{collections::BTreeMap, sync::Arc};

use futures::future::OptionFuture;
use jiff::Timestamp;
use reqwest::Url;
use serde_json::json;
use url::Host;
use uuid::Uuid;
use zirbana::filesystem::Source;
use zirbana::names::VariableName;
use zirbana::provider::{self, DnsZone};
use zirbana::{hosting::HostedService, machine::Capacity, machine::assets::DiskPlacement, network};
use zirbana_accounts::{Location, Observation, Provider, Resource, Scope, Supplier, aws, azure, cloudflare, digitalocean, google, incus, neon};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Disk, Image, Snapshot};
use zirbana_compute::inventory::{Compute, Suppliers};
use zirbana_compute::machines::{Machine, hostinger};
use zirbana_dns::name_servers::resolver;
use zirbana_dns::records::{RecordKey, RecordSet};
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider, zones::Zone};
use zirbana_edge::{CacheRules, Tunnels};
use zirbana_managed_databases::endpoints::ServerName;
use zirbana_managed_databases::offers::{Catalog, Offer, Terms};
use zirbana_managed_databases::{pools::Pooling, servers::Engine};
use zirbana_mesh_networks::{Mesh, access::Policies, netbird, peers::Peer};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{self, Bucket};
use zirbana_postgres::installation::OLDEST_MAJOR;
use zirbana_virtual_networks::networks::Networks;
use zirbana_volumes::offers::Offers;

use super::credentials::{Aws, Azure, Cloudflare, CredentialSets, Digitalocean, Google, Hostinger, Incus, Login, Neon, Netbird, R2Buckets, Secret, Spaces, Tailscale};
use super::{AccountError, Accounts};
use crate::DeploymentError;
use crate::state::work::filesystems::{HostedFilesystem, Service};
use crate::state::work::storage;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place<'declared> {
    Aws { region: &'declared str, zone: Option<&'declared str> },
    AwsBuckets { region: &'declared str },
    Azure { subscription: &'declared str, group: Option<&'declared str>, region: Option<&'declared str>, zone: Option<&'declared str> },
    Cloudflare { account: Option<&'declared str> },
    CloudflareBuckets,
    Digitalocean { region: Option<&'declared str> },
    DigitaloceanSpaces { region: &'declared str },
    Google { project: &'declared str, region: Option<&'declared str>, zone: Option<&'declared str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'declared provider::incus::Endpoint, project: &'declared str, pool: Option<&'declared str> },
    Neon { organization: Option<&'declared str>, region: &'declared str },
    Netbird { endpoint: &'declared Url },
    Tailscale { tailnet: &'declared str },
}

impl<'declared> Place<'declared> {
    pub(crate) fn of_capacity(capacity: &'declared Capacity, id: Option<&'declared str>) -> Option<Self> {
        Some(match capacity {
            Capacity::Ssh(_) => return None,
            Capacity::Aws(spec) => Self::Aws { region: &spec.region, zone: spec.zone.as_deref() },
            Capacity::Azure(spec) => {
                let holding = || azure::ResourceId::parse(id?)?.resource_group();
                Self::Azure { subscription: &spec.subscription, group: spec.resource_group.as_deref().or_else(holding), region: Some(&spec.region), zone: spec.zone.as_deref() }
            }
            Capacity::Digitalocean(spec) => Self::Digitalocean { region: spec.region.as_deref() },
            Capacity::Google(spec) => Self::Google { project: &spec.project, region: None, zone: Some(&spec.zone) },
            Capacity::Hostinger(spec) => Self::Hostinger { data_center: spec.data_center },
            Capacity::Incus(spec) => Self::Incus { endpoint: &spec.endpoint, project: &spec.project, pool: spec.pool.as_deref() },
        })
    }

    pub(crate) fn of_zone(zone: &'declared DnsZone) -> Option<Self> {
        Some(match zone {
            DnsZone::External { .. } => return None,
            DnsZone::Aws(spec) => Self::Aws { region: spec.at.region.as_deref().unwrap_or("us-east-1"), zone: None },
            DnsZone::Azure(spec) => Self::Azure { subscription: &spec.at.subscription, group: Some(&spec.at.resource_group), region: None, zone: None },
            DnsZone::Cloudflare(spec) => Self::Cloudflare { account: spec.at.account.as_deref() },
            DnsZone::Digitalocean(_) => Self::Digitalocean { region: None },
            DnsZone::Google(spec) => Self::Google { project: &spec.at.project, region: None, zone: None },
        })
    }

    pub(crate) fn of_mesh(mesh: &'declared network::Mesh) -> Option<Self> {
        match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, .. }) => Some(Self::Netbird { endpoint: endpoint.as_ref() }),
            network::Mesh::Tailscale(network::Tailnet { tailnet, .. }) => Some(Self::Tailscale { tailnet }),
            network::Mesh::Wireguard(_) => None,
        }
    }

    pub(crate) fn of_filesystem(source: &'declared Source) -> Option<Self> {
        Some(match source {
            Source::Nfs { .. } | Source::NfsExport { .. } => return None,
            Source::AwsEfs(spec) => Self::Aws { region: &spec.region, zone: spec.zone.as_deref() },
            Source::AzureFiles(spec) => Self::Azure { subscription: &spec.subscription, group: Some(&spec.resource_group), region: Some(&spec.region), zone: None },
            Source::GoogleFilestore(spec) => match &spec.location {
                provider::google::Location::Region(region) => Self::Google { project: &spec.project, region: Some(region), zone: None },
                provider::google::Location::Zone(zone) => Self::Google { project: &spec.project, region: None, zone: Some(zone) },
            },
        })
    }

    pub(crate) fn of_recorded_filesystem(filesystem: &'declared HostedFilesystem) -> Option<Self> {
        match (&filesystem.scope.location, &filesystem.service) {
            (storage::Location::Aws { region, zone }, Service::Efs { .. }) => Some(Self::Aws { region, zone: zone.as_deref() }),
            (storage::Location::Azure { subscription, region, .. }, Service::AzureFiles { resource_group, .. }) =>
                Some(Self::Azure { subscription, group: Some(resource_group), region: Some(region), zone: None }),
            (storage::Location::Google { project, zone }, Service::Filestore { region, .. }) => Some(Self::Google { project, region: region.as_deref(), zone: zone.as_deref() }),
            _ => None,
        }
    }

    pub(crate) const fn follows_server(self) -> bool { matches!(self, Self::Aws { zone: None, .. } | Self::Azure { zone: None, .. } | Self::Digitalocean { region: None }) }

    fn of_database(host: &Host<String>, name: Option<&'declared ServerName>, declared: &'declared str) -> Option<Self> {
        let google = |project| Self::Google { project, region: None, zone: None };
        match (host, name) {
            (Host::Ipv4(_), _) if is_project(declared) => Some(google(declared)),
            (Host::Domain(_), Some(ServerName { provider: Provider::Aws, region: Some(region), .. })) => Some(Self::Aws { region, zone: None }),
            (Host::Domain(_), Some(ServerName { provider: Provider::Azure, .. })) => Some(Self::Azure { subscription: declared, group: None, region: None, zone: None }),
            (Host::Domain(_), Some(ServerName { provider: Provider::Digitalocean, .. })) => Some(Self::Digitalocean { region: None }),
            (Host::Domain(_), Some(ServerName { provider: Provider::Neon, region: Some(region), .. })) => Some(Self::Neon { organization: Some(declared), region }),
            (Host::Domain(_), Some(ServerName { provider: Provider::Google, account, .. })) => Some(google(account.as_deref().unwrap_or(declared))),
            _ => None,
        }
    }

    fn located(self, observed: &'declared Location) -> Self {
        match self {
            Self::Aws { region, zone: None } => Self::Aws { region, zone: observed.zone.as_deref() },
            Self::Azure { subscription, group, region, zone: None } => Self::Azure { subscription, group, region, zone: observed.zone.as_deref() },
            Self::Digitalocean { region: None } => Self::Digitalocean { region: observed.region.as_deref() },
            place => place,
        }
    }

    fn within(self, placement: Option<&'declared DiskPlacement>) -> Self {
        match (self, placement) {
            (Self::Azure { subscription, region, zone, .. }, Some(DiskPlacement::ResourceGroup(group))) => Self::Azure { subscription, group: Some(group), region, zone },
            (Self::Incus { endpoint, project, .. }, Some(DiskPlacement::StoragePool(pool))) => Self::Incus { endpoint, project, pool: Some(pool) },
            (place, _) => place,
        }
    }

    pub(crate) const fn provider(self) -> Provider { self.supplier().0 }

    pub(crate) fn secret(self, scope: Option<&VariableName>) -> Option<Secret> { self.supplier().1.map(|sets| Secret::credential(scope, sets)) }

    const fn supplier(self) -> (Provider, Option<CredentialSets>) {
        match self {
            Self::Aws { .. } | Self::AwsBuckets { .. } => (Provider::Aws, Some(Aws::SETS)),
            Self::Azure { .. } => (Provider::Azure, Some(Azure::SETS)),
            Self::Cloudflare { .. } => (Provider::Cloudflare, Some(Cloudflare::SETS)),
            Self::CloudflareBuckets => (Provider::Cloudflare, Some(R2Buckets::SETS)),
            Self::Digitalocean { .. } => (Provider::Digitalocean, Some(Digitalocean::SETS)),
            Self::DigitaloceanSpaces { .. } => (Provider::Digitalocean, Some(Spaces::SETS)),
            Self::Google { .. } => (Provider::Google, Some(Google::SETS)),
            Self::Hostinger { .. } => (Provider::Hostinger, Some(Hostinger::SETS)),
            Self::Incus { endpoint: provider::incus::Endpoint::Unix(_), .. } => (Provider::Incus, None),
            Self::Incus { endpoint: provider::incus::Endpoint::Https(_), .. } => (Provider::Incus, Some(Incus::SETS)),
            Self::Neon { .. } => (Provider::Neon, Some(Neon::SETS)),
            Self::Netbird { .. } => (Provider::Netbird, Some(Netbird::SETS)),
            Self::Tailscale { .. } => (Provider::Tailscale, Some(Tailscale::SETS)),
        }
    }
}

impl<'declared> From<&'declared HostedService> for Place<'declared> {
    fn from(offering: &'declared HostedService) -> Self {
        match offering {
            HostedService::AwsRds(spec) => Self::Aws { region: &spec.region, zone: None },
            HostedService::AwsObjectStorage(spec) => Self::AwsBuckets { region: &spec.region },
            HostedService::AzurePostgres(spec) => Self::Azure { subscription: &spec.subscription, group: Some(&spec.resource_group), region: Some(&spec.region), zone: None },
            HostedService::CloudflareR2 {} => Self::CloudflareBuckets,
            HostedService::DigitaloceanPostgres(spec) => Self::Digitalocean { region: Some(&spec.region) },
            HostedService::DigitaloceanSpaces(spec) => Self::DigitaloceanSpaces { region: &spec.region },
            HostedService::GoogleCloudSql(spec) => Self::Google { project: &spec.project, region: Some(&spec.region), zone: None },
            HostedService::NeonPostgres(spec) => Self::Neon { organization: spec.organization.as_deref(), region: &spec.region },
        }
    }
}

impl<'declared> From<&'declared network::Provider> for Place<'declared> {
    fn from(provider: &'declared network::Provider) -> Self {
        match provider {
            network::Provider::Aws(network::Region { region, .. }) => Self::Aws { region, zone: None },
            network::Provider::Azure(network::ResourceGroup { subscription, resource_group, region, .. }) =>
                Self::Azure { subscription, group: Some(resource_group), region: Some(region), zone: None },
            network::Provider::Digitalocean(network::Region { region, .. }) => Self::Digitalocean { region: Some(region) },
            network::Provider::Google(network::CloudProject { project, .. }) => Self::Google { project, region: None, zone: None },
        }
    }
}

// --- [ZONES]

pub(crate) type ServedRecords = Arc<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>>;

// --- [CAPABILITIES]

pub(crate) trait Databases: Catalog + Pooling {}

impl<T: Catalog + Pooling> Databases for T {}

pub(crate) trait Capability {
    const NAME: &'static str;

    fn among(account: Capabilities) -> Option<Arc<Self>>;
}

macro_rules! capabilities {
    ($($field:ident: $supplier:ty = $name:literal),+ $(,)?) => {
        pub(crate) struct Capabilities { $($field: Option<Arc<$supplier>> = None),+ }

        $(
            impl Capability for $supplier {
                const NAME: &'static str = $name;

                fn among(account: Capabilities) -> Option<Arc<Self>> { account.$field }
            }
        )+
    };
}

capabilities! {
    buckets: dyn Supplier<Bucket> = "object storage",
    compute: dyn Compute = "machines",
    databases: dyn Databases = "managed databases",
    filesystems: dyn Offers = "shared filesystems",
    networks: dyn Networks = "networks",
    zones: dyn ZoneProvider = "DNS zones",
}

macro_rules! supplying {
    ($account:expr => $($capability:ident),+) => {{
        let account = Arc::new($account);
        Capabilities { $($capability: Some(account.clone()),)+ .. }
    }};
}

// --- [MESHES]

#[derive(Debug, Clone)]
pub(crate) struct MeshAccount {
    pub mesh: Mesh,
    pub access: Arc<dyn Policies>,
    pub peers: Arc<dyn Supplier<Peer>>,
}

impl MeshAccount {
    fn new(client: impl Policies + Clone + Into<Mesh> + Supplier<Peer> + 'static) -> Self { Self { mesh: client.clone().into(), access: Arc::new(client.clone()), peers: Arc::new(client) } }
}

// --- [COMPUTE]

#[derive(Debug)]
pub(crate) struct Account(Arc<dyn Compute>);

impl Account {
    pub(crate) fn compute(&self) -> &dyn Compute { &*self.0 }

    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { self.0.suppliers().machines }

    pub(crate) fn storage<T: ComputeResource>(&self) -> Result<&dyn Supplier<T>, AccountError> {
        T::among(self.0.suppliers()).ok_or_else(|| AccountError::Unavailable { target: self.0.provider().to_string(), missing: T::NAME })
    }
}

pub(crate) trait ComputeResource: Resource {
    const NAME: &'static str;

    fn among(suppliers: Suppliers<'_>) -> Option<&dyn Supplier<Self>>;
}

macro_rules! compute_resources {
    ($($kind:ident in $field:ident),+) => {$(
        impl ComputeResource for $kind {
            const NAME: &'static str = concat!("independent ", stringify!($field));

            fn among(suppliers: Suppliers<'_>) -> Option<&dyn Supplier<Self>> { suppliers.$field }
        }
    )+};
}

compute_resources!(Disk in disks, Snapshot in snapshots, Image in images, Address in addresses);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn network_capabilities(provider: &network::Provider) -> zirbana_virtual_networks::resources::NetworkCapabilities {
    use zirbana_accounts::Kind;
    use zirbana_virtual_networks::resources::Network;

    match provider {
        network::Provider::Aws(_) => <Network as Kind<aws::Account>>::capabilities(),
        network::Provider::Azure(_) => <Network as Kind<azure::Subscription>>::capabilities(),
        network::Provider::Digitalocean(_) => <Network as Kind<digitalocean::Team>>::capabilities(),
        network::Provider::Google(_) => <Network as Kind<google::Project>>::capabilities(),
    }
}

fn is_project(account: &str) -> bool { account.starts_with(|first: char| first.is_ascii_lowercase()) && Uuid::try_parse(account).is_err() }

impl Accounts {
    pub(super) async fn open<T: Capability + ?Sized>(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Arc<T>, AccountError> {
        let account = self.capabilities(place, target).await?;
        T::among(account).ok_or_else(|| AccountError::Unavailable { target: place.provider().to_string(), missing: T::NAME })
    }

    async fn capabilities(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Capabilities, AccountError> {
        let text = |name: Option<&str>| name.map(str::to_owned);
        let location = |region, zone| Location { region: text(region), zone: text(zone) };
        Ok(match place {
            Place::Aws { region, zone } => supplying!(self.aws(Some(region), target).await?.in_zone(zone) => compute, databases, filesystems, networks, zones),
            Place::AwsBuckets { region } => {
                let account = self.aws(Some(region), target).await?;
                supplying!(ObjectStorage::aws(account.config(), account.location().clone()) => buckets)
            }
            Place::Azure { subscription, group, region, zone } => {
                let client = self.client(Azure, target).await?;
                supplying!(azure::Subscription { client, id: subscription.to_owned(), group: text(group), location: location(region, zone) } => compute, databases, filesystems, networks, zones)
            }
            Place::Cloudflare { account } => supplying!(cloudflare::Account { client: self.client(Cloudflare, target).await?, id: text(account) } => zones),
            Place::CloudflareBuckets => {
                let (client, endpoint, key) = self.login(R2Buckets, target)?;
                supplying!(buckets::cloudflare::Buckets::at(client, endpoint, key).await? => buckets)
            }
            Place::Digitalocean { region } => supplying!(digitalocean::Team::new(self.client(Digitalocean, target).await?, text(region)) => compute, databases, networks, zones),
            Place::DigitaloceanSpaces { region } => supplying!(ObjectStorage::digitalocean(region, self.login(Spaces, target)?) => buckets),
            Place::Google { project, region, zone } => {
                let client = self.client(Google, target).await?;
                supplying!(google::Project { client, id: project.to_owned(), location: location(region, zone) } => compute, databases, filesystems, networks, zones)
            }
            Place::Hostinger { data_center } => supplying!(hostinger::Account::new(self.client(Hostinger, target).await?, data_center) => compute),
            Place::Incus { endpoint, project, pool } => supplying!(incus::Project::new(self.incus(endpoint, project).await?, text(pool)) => compute),
            Place::Neon { organization, region } => supplying!(neon::Account::new(self.client(Neon, target).await?, text(organization), Some(region.to_owned())) => databases),
            Place::Netbird { .. } | Place::Tailscale { .. } => Capabilities { .. },
        })
    }

    // --- [MACHINES]

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> { self.scope(capacity.credential_scope()).placed(capacity, id, None, None).await }

    pub(crate) async fn placed(&self, capacity: &Capacity, id: Option<&str>, placement: Option<&DiskPlacement>, location: Option<&Location>) -> Result<Account, AccountError> {
        let place = Place::of_capacity(capacity, id).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "provider account" })?;
        let place = location.map_or(place, |location| place.located(location)).within(placement);
        self.open(place, capacity).await.map(Account)
    }

    // --- [DATABASES]

    pub(crate) async fn database_account(&self, target: impl fmt::Display, offering: &HostedService) -> Result<Arc<dyn Databases>, AccountError> {
        self.scope(offering.terms().credential).open(offering.into(), target).await
    }

    pub(crate) async fn holder(&self, host: &Host<String>, declared: &str) -> Result<Option<String>, DeploymentError> {
        let name = host.to_string();
        let server = ServerName::parse(&name);
        let Some(place) = Place::of_database(host, server.as_ref(), declared) else { return Ok(None) };
        let account = match self.open::<dyn Databases>(place, &name).await {
            Err(AccountError::MissingCredential { .. }) => return Ok(None),
            account => account?,
        };
        match account.find_host(&name).await {
            Ok(Some(_)) => Ok(account.account().await?),
            Err(error) if error.signed_out().is_none() => Err(error.into()),
            Ok(None) | Err(_) => Ok(None),
        }
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let Some(size) = offering.terms().size else { return Ok(None) };
        let tier = if let HostedService::AzurePostgres(spec) = offering { Some(spec.tier.as_ref()) } else { None };
        let catalog: Arc<dyn Catalog> = self.database_account(offering, offering).await?;
        let admits = offering.terms().admits.is_some();
        Ok(Some(catalog.offer(&Terms { engine: Engine::Postgres, size: &size, tier, major, oldest_major: Some(OLDEST_MAJOR), admits, at }).await?))
    }

    // --- [FILESYSTEMS]

    pub(crate) async fn filesystems<T: Capability + ?Sized>(&self, source: &Source, credential: Option<&VariableName>, target: impl fmt::Display) -> Result<Arc<T>, AccountError> {
        let place = Place::of_filesystem(source).ok_or_else(|| AccountError::Unavailable { target: target.to_string(), missing: T::NAME })?;
        self.scope(credential).open(place, target).await
    }

    pub(crate) async fn recorded_filesystems(&self, filesystem: &HostedFilesystem, target: impl fmt::Display) -> Result<Arc<dyn Offers>, AccountError> {
        let place = Place::of_recorded_filesystem(filesystem).ok_or_else(|| AccountError::Unavailable { target: target.to_string(), missing: <dyn Offers>::NAME })?;
        self.scope(filesystem.scope.credential.as_ref()).open(place, target).await
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> {
        self.scope(provider.credential_scope()).open(provider.into(), target).await
    }

    pub(crate) async fn mesh(&self, mesh: &network::Mesh) -> Result<MeshAccount, AccountError> {
        let account = self.scope(mesh.credential_scope());
        match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, groups, .. }) => {
                let beside_wireguard = network::Wireguard { .. }.port.saturating_add(1);
                let client = netbird::Client::connect(endpoint.as_ref().clone(), account.login(Netbird, mesh)?)?;
                Ok(MeshAccount::new(client.in_groups(groups.iter().map(ToString::to_string).collect()).listening_on(beside_wireguard)))
            }
            network::Mesh::Tailscale(network::Tailnet { tailnet, tags, .. }) =>
                Ok(MeshAccount::new(account.client(Tailscale, mesh).await?.tailnet(tailnet).tagged(tags.iter().map(ToString::to_string).collect()))),
            network::Mesh::Wireguard(_) => Err(AccountError::Unavailable { target: mesh.to_string(), missing: "control plane" }),
        }
    }

    // --- [ZONES]

    pub(crate) async fn zone_provider(&self, zone: &DnsZone) -> Result<Option<Arc<dyn ZoneProvider>>, AccountError> {
        let account = self.scope(zone.credential_scope());
        OptionFuture::from(Place::of_zone(zone).map(|place| account.open(place, zone.id()))).await.transpose()
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> { self.open_zone(zone, zone.managed().and_then(|(origin, _)| origin.id())).await }

    pub(crate) async fn open_zone(&self, zone: &DnsZone, id: Option<&str>) -> Result<ZoneClient, AccountError> {
        let domain = zone.id().domain().as_ref();
        let open = async || {
            Ok(match self.zone_provider(zone).await? {
                Some(provider) => ZoneClient::open(provider, domain, id).await?,
                None => ZoneClient::external(domain, resolver()?).await?,
            })
        };
        self.clients.get(&[json!(zone).to_string().as_str(), id.unwrap_or_default()].join("/"), open).await
    }

    pub(crate) async fn served_records(&self, zone: &ZoneClient, records: impl FnOnce() -> Vec<RecordSet>) -> Result<ServedRecords, AccountError> {
        let Observation { identity, observed, .. } = zone.zone();
        self.clients.get(&format!("{observed}/{}", identity.id), async || Ok(Arc::new(zone.record_sets(&records()).await?))).await
    }

    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &provider::cloudflare::Tunnel) -> Result<Tunnels, DeploymentError> {
        let id = self.zone_client(zone).await?.zone().observed.account.clone();
        let client = self.scope(tunnel.credential.as_ref()).cloudflare(zone.id()).await?;
        Ok(Tunnels::open(cloudflare::Account { client, id }).await?)
    }

    pub(crate) async fn cloudflare(&self, target: impl fmt::Display) -> Result<cloudflare::Client, AccountError> { self.client(Cloudflare, target).await }

    pub(crate) async fn cache_rules(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<CacheRules>, AccountError> {
        let DnsZone::Cloudflare(_) = zone else { return Ok(None) };
        let client = self.scope(zone.credential_scope()).cloudflare(zone.id()).await?;
        Ok(Some(CacheRules::new(client, authority.identity.id.clone())))
    }
}
