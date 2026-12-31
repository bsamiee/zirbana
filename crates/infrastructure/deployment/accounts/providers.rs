use core::{fmt, num::NonZero};
use std::{collections::BTreeMap, sync::Arc};

use futures::future::OptionFuture;
use jiff::Timestamp;
use serde_json::json;
use url::Host;
use uuid::Uuid;
use zirbana::filesystem::Source;
use zirbana::provider::{self, DnsZone, ProviderLocation, ProviderScope};
use zirbana::{hosting::HostedService, machine::Capacity, network};
use zirbana_accounts::{Location, Observation, Provider, Refusal, Resource, Supplier, aws, azure, cloudflare, digitalocean, google, incus, neon};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Disk, Image, Snapshot};
use zirbana_compute::machines::{Machine, hostinger};
use zirbana_compute::{Compute, Suppliers};
use zirbana_dns::name_servers::resolver;
use zirbana_dns::records::{RecordKey, RecordSet};
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider, zones::Zone};
use zirbana_edge::Tunnels;
use zirbana_managed_databases::endpoints::ServerName;
use zirbana_managed_databases::offers::{Offer, Terms};
use zirbana_managed_databases::{DatabaseService, ServerClient, servers::Engine};
use zirbana_mesh_networks::{Mesh, netbird};
use zirbana_postgres::installation::OLDEST_MAJOR;
use zirbana_virtual_networks::networks::Networks;
use zirbana_volumes::offers::Offers;

use super::credentials::{Azure, Cloudflare, Digitalocean, Google, Hostinger, Neon, Netbird, Tailscale, supplier};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONES]

pub(crate) type ServedRecords = Arc<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>>;

// --- [CAPABILITIES]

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
    compute: dyn Compute = "machines",
    databases: dyn DatabaseService = "managed databases",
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

// --- [COMPUTE]

#[derive(Debug)]
pub(crate) struct Account(Arc<dyn Compute>);

impl Account {
    pub(crate) fn compute(&self) -> &dyn Compute { &*self.0 }

    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { &*self.0 }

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

fn database_location<'declared>(host: &Host<String>, name: Option<&'declared ServerName>, declared: &'declared str) -> Option<ProviderLocation<'declared>> {
    let google = |project| ProviderLocation::Google { project, region: None, zone: None };
    let is_project = declared.starts_with(|first: char| first.is_ascii_lowercase()) && Uuid::try_parse(declared).is_err();
    match (host, name) {
        (Host::Ipv4(_), _) if is_project => Some(google(declared)),
        (Host::Domain(_), Some(ServerName { provider: Provider::Aws, region: Some(region), .. })) => Some(ProviderLocation::Aws { region, zone: None }),
        (Host::Domain(_), Some(ServerName { provider: Provider::Azure, .. })) => Some(ProviderLocation::Azure { subscription: declared, region: None, zone: None }),
        (Host::Domain(_), Some(ServerName { provider: Provider::Digitalocean, .. })) => Some(ProviderLocation::Digitalocean { region: None }),
        (Host::Domain(_), Some(ServerName { provider: Provider::Neon, region: Some(region), .. })) => Some(ProviderLocation::Neon { organization: Some(declared), region }),
        (Host::Domain(_), Some(ServerName { provider: Provider::Google, account, .. })) => Some(google(account.as_deref().unwrap_or(declared))),
        _ => None,
    }
}

impl Accounts {
    async fn open<T: Capability + ?Sized>(&self, scope: ProviderScope<'_>, target: impl fmt::Display) -> Result<Arc<T>, AccountError> {
        let account = self.scope(scope.credential).capabilities(scope, target).await?;
        T::among(account).ok_or_else(|| AccountError::Unavailable { target: supplier(scope.location).0.to_string(), missing: T::NAME })
    }

    async fn capabilities(&self, ProviderScope { location, placement, .. }: ProviderScope<'_>, target: impl fmt::Display) -> Result<Capabilities, AccountError> {
        let text = |name: Option<&str>| name.map(str::to_owned);
        let place = |region, zone| Location { region: text(region), zone: text(zone) };
        Ok(match location {
            ProviderLocation::Aws { region, zone } => supplying!(self.aws(Some(region), target).await?.in_zone(zone) => compute, databases, filesystems, networks, zones),
            ProviderLocation::Azure { subscription, region, zone } => {
                let client = self.client(Azure, target).await?;
                supplying!(azure::Subscription::new(client, subscription, placement, place(region, zone)) => compute, databases, filesystems, networks, zones)
            }
            ProviderLocation::Cloudflare { account } => supplying!(cloudflare::Account { client: self.client(Cloudflare, target).await?, id: text(account) } => zones),
            ProviderLocation::Digitalocean { region } => supplying!(digitalocean::Team::new(self.client(Digitalocean, target).await?, text(region)) => compute, databases, networks, zones),
            ProviderLocation::Google { project, region, zone } => {
                let client = self.client(Google, target).await?;
                supplying!(google::Project::new(client, project, place(region, zone)) => compute, databases, filesystems, networks, zones)
            }
            ProviderLocation::Hostinger { data_center } => supplying!(hostinger::Account::new(self.client(Hostinger, target).await?, data_center) => compute),
            ProviderLocation::Incus { endpoint, project } => supplying!(incus::Project::new(self.incus(endpoint, project).await?, text(placement)) => compute),
            ProviderLocation::Neon { organization, region } => supplying!(neon::Account::new(self.client(Neon, target).await?, text(organization), Some(region.to_owned())) => databases),
            ProviderLocation::Netbird { .. } | ProviderLocation::Tailscale { .. } => Capabilities { .. },
        })
    }

    // --- [MACHINES]

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> {
        let scope = capacity.provider_scope().ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "provider account" })?;
        self.account(scope, capacity, id).await
    }

    pub(crate) async fn account(&self, scope: ProviderScope<'_>, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> {
        let placement = scope.placement.or_else(|| azure::ResourceId::parse(id?)?.resource_group());
        self.open(ProviderScope { placement, ..scope }, capacity).await.map(Account)
    }

    // --- [DATABASES]

    pub(crate) async fn database_account(&self, target: impl fmt::Display, offering: &HostedService) -> Result<Arc<dyn DatabaseService>, AccountError> {
        self.open(offering.provider_scope(), target).await
    }

    pub(crate) async fn holder(&self, host: &Host<String>, declared: &str) -> Result<Option<String>, DeploymentError> {
        let name = host.to_string();
        let server = ServerName::parse(&name);
        let Some(location) = database_location(host, server.as_ref(), declared) else { return Ok(None) };
        let account = match self.open::<dyn DatabaseService>(ProviderScope { credential: self.prefix.as_ref(), location, .. }, &name).await {
            Err(AccountError::MissingCredential { .. }) => return Ok(None),
            account => account?,
        };
        match ServerClient::find(account, &name).await {
            Err(error) if error.signed_out().is_none() => Err(error.into()),
            found => Ok(found.ok().flatten().and_then(|client| client.reference.account)),
        }
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let Some(size) = offering.terms().size else { return Ok(None) };
        let tier = if let HostedService::AzurePostgres(spec) = offering { Some(spec.tier.as_ref()) } else { None };
        let service = self.database_account(offering, offering).await?;
        let admits = offering.terms().admits.is_some();
        Ok(Some(service.offer(&Terms { engine: Engine::Postgres, size: &size, tier, major, oldest_major: Some(OLDEST_MAJOR), admits, at }).await?))
    }

    // --- [FILESYSTEMS]

    pub(crate) async fn filesystems<T: Capability + ?Sized>(&self, source: &Source, target: impl fmt::Display) -> Result<Arc<T>, AccountError> {
        let scope = source.provider_scope().ok_or_else(|| AccountError::Unavailable { target: target.to_string(), missing: T::NAME })?;
        self.open(scope, target).await
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> { self.open(provider.provider_scope(), target).await }

    pub(crate) async fn mesh(&self, mesh: &network::Mesh) -> Result<Mesh, AccountError> {
        let account = self.scope(mesh.provider_scope().and_then(|scope| scope.credential));
        let open = async || match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, groups, .. }) => {
                let beside_wireguard = network::Wireguard { .. }.port.saturating_add(1);
                let client = netbird::Client::connect(endpoint.as_ref().clone(), account.login(Netbird, mesh).await?)?;
                Ok(client.in_groups(groups.iter().map(ToString::to_string).collect()).listening_on(beside_wireguard).into())
            }
            network::Mesh::Tailscale(network::Tailnet { tailnet, tags, .. }) => Ok(account.client(Tailscale, mesh).await?.tailnet(tailnet, tags.iter().map(ToString::to_string).collect()).into()),
            network::Mesh::Wireguard(_) => Err(AccountError::Unavailable { target: mesh.to_string(), missing: "control plane" }),
        };
        self.clients.get(&json!(mesh).to_string(), open).await
    }

    // --- [ZONES]

    pub(crate) async fn zone_provider(&self, zone: &DnsZone) -> Result<Option<Arc<dyn ZoneProvider>>, AccountError> {
        OptionFuture::from(zone.provider_scope().map(|scope| self.open(scope, zone.id()))).await.transpose()
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> { self.open_zone(zone, zone.managed().and_then(|(origin, _)| origin.id())).await }

    async fn open_zone(&self, zone: &DnsZone, id: Option<&str>) -> Result<ZoneClient, AccountError> {
        let domain = zone.id().domain().as_ref();
        let open = async || {
            Ok(match self.zone_provider(zone).await? {
                Some(provider) => ZoneClient::open(provider, domain, id).await?,
                None => ZoneClient::external(domain, resolver()?).await?,
            })
        };
        self.clients.get(&[json!(zone).to_string().as_str(), id.unwrap_or_default()].join("/"), open).await
    }

    pub(crate) async fn recorded_zone(&self, zone: &DnsZone, id: &str, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
        let Some(provider) = self.zone_provider(zone).await? else { return Ok(Some(self.zone_client(zone).await?)) };
        let domain = zone.id().domain().as_ref();
        match self.open_zone(zone, Some(id)).await {
            Err(AccountError::Dns(DnsError::Provider(gone))) if gone.refusal() == Some(Refusal::Absent) => Ok(provider.verify_scope(domain, account, None).await.map(|()| None)?),
            Ok(opened) if account.is_some() && opened.zone().observed.account.as_deref() != account => Err(provider.provider().refuse(domain, "the zone is in another account").into()),
            opened => Ok(opened.map(Some)?),
        }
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

    pub(crate) async fn edge_zone(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<zirbana_edge::Zone>, AccountError> {
        let DnsZone::Cloudflare(provider::Zone { credential, .. }) = zone else { return Ok(None) };
        let client = self.scope(credential.as_ref()).cloudflare(zone.id()).await?;
        Ok(Some(zirbana_edge::Zone { client, id: authority.identity.id.clone(), apex: zone.id().domain().to_string() }))
    }
}
