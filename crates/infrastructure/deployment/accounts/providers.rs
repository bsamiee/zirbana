use core::fmt;
use core::num::NonZero;
use std::sync::Arc;

use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::machine::assets::DiskPlacement;
use zirbana::network;
use zirbana::provider::{self, DnsZone, ObjectStorage};
use zirbana_accounts::{Location, Observation, Provider, Resource, Supplier, aws, azure, digitalocean, google, incus};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Disk, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::inventory::{Compute, Stock};
use zirbana_compute::machines::{Machine, hostinger};
use zirbana_dns::zones::Zone;
use zirbana_dns::zones::cloudflare::Zones;
use zirbana_dns::{ZoneClient, ZoneProvider};
use zirbana_edge::cloudflare::{CacheRules, Tunnels};
use zirbana_managed_databases::offers::{Catalog, Offer, Terms};
use zirbana_managed_databases::servers::Engine;
use zirbana_mesh_networks::peers::Peer;
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::Networks;

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'declared> {
    Aws { region: &'declared str, zone: Option<&'declared str> },
    Azure { subscription: &'declared str, group: Option<&'declared str>, region: Option<&'declared str>, zone: Option<&'declared str> },
    Digitalocean { region: Option<&'declared str> },
    Google { project: &'declared str, region: Option<&'declared str>, zone: Option<&'declared str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { machine: &'declared provider::incus::Machine, pool: Option<&'declared str> },
}

impl<'declared> Place<'declared> {
    pub(crate) fn of_capacity(capacity: &'declared Capacity, id: Option<&'declared str>) -> Option<Self> {
        Some(match capacity {
            Capacity::Ssh(_) => return None,
            Capacity::Aws(spec) => Self::Aws { region: &spec.region, zone: spec.zone.as_deref() },
            Capacity::Azure(spec) => {
                let holding = || id?.split('/').skip_while(|part| !part.eq_ignore_ascii_case("resourceGroups")).nth(1);
                Self::Azure { subscription: &spec.subscription, group: spec.resource_group.as_deref().or_else(holding), region: Some(&spec.region), zone: spec.zone.as_deref() }
            }
            Capacity::Digitalocean(spec) => Self::Digitalocean { region: spec.region.as_deref() },
            Capacity::Google(spec) => Self::Google { project: &spec.project, region: None, zone: Some(&spec.zone) },
            Capacity::Hostinger(spec) => Self::Hostinger { data_center: spec.data_center },
            Capacity::Incus(spec) => Self::Incus { machine: spec, pool: spec.pool.as_deref() },
        })
    }

    pub(crate) fn of_service(offering: &'declared HostedService) -> Option<Self> {
        match offering {
            HostedService::AwsRds(provider::aws::Rds { region, .. }) | HostedService::AwsObjectStorage(ObjectStorage { region, .. }) => Some(Self::Aws { region, zone: None }),
            HostedService::AzurePostgres(spec) => Some(Self::Azure { subscription: &spec.subscription, group: None, region: Some(&spec.region), zone: None }),
            HostedService::GoogleCloudSql(spec) => Some(Self::Google { project: &spec.project, region: Some(&spec.region), zone: None }),
            HostedService::DigitaloceanPostgres(spec) => Some(Self::Digitalocean { region: Some(&spec.region) }),
            HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} | HostedService::DopplerProject {} => None,
        }
    }

    pub(crate) fn of_zone(zone: &'declared DnsZone) -> Option<Self> {
        match zone {
            DnsZone::External { .. } | DnsZone::Cloudflare(_) => None,
            DnsZone::Aws(place) => Some(Self::Aws { region: place.at.region.as_deref().unwrap_or("us-east-1"), zone: None }),
            DnsZone::Azure(place) => Some(Self::Azure { subscription: &place.at.subscription, group: Some(&place.at.resource_group), region: None, zone: None }),
            DnsZone::Digitalocean(_) => Some(Self::Digitalocean { region: None }),
            DnsZone::Google(place) => Some(Self::Google { project: &place.at.project, region: None, zone: None }),
        }
    }

    fn within(self, placement: Option<&'declared DiskPlacement>) -> Self {
        match (self, placement) {
            (Self::Azure { subscription, region, zone, .. }, Some(DiskPlacement::ResourceGroup(group))) => Self::Azure { subscription, group: Some(group), region, zone },
            (Self::Incus { machine, .. }, Some(DiskPlacement::StoragePool(pool))) => Self::Incus { machine, pool: Some(pool) },
            (place, _) => place,
        }
    }

    pub(crate) const fn provider(&self) -> Provider {
        match self {
            Self::Aws { .. } => Provider::Aws,
            Self::Azure { .. } => Provider::Azure,
            Self::Digitalocean { .. } => Provider::Digitalocean,
            Self::Google { .. } => Provider::Google,
            Self::Hostinger { .. } => Provider::Hostinger,
            Self::Incus { .. } => Provider::Incus,
        }
    }
}

impl<'declared> From<&'declared network::Provider> for Place<'declared> {
    fn from(provider: &'declared network::Provider) -> Self {
        match provider {
            network::Provider::Aws(network::Region { region, .. }) => Self::Aws { region, zone: None },
            network::Provider::Azure(network::ResourceGroup { subscription, resource_group, region, .. }) => Self::Azure { subscription, group: Some(resource_group), region: Some(region), zone: None },
            network::Provider::Digitalocean(network::Region { region, .. }) => Self::Digitalocean { region: Some(region) },
            network::Provider::Google(network::CloudProject { project, .. }) => Self::Google { project, region: None, zone: None },
        }
    }
}

// --- [ACCOUNTS]

pub(crate) trait Cloud: Compute + Networks + ZoneProvider + Catalog {}

impl<Held: Compute + Networks + ZoneProvider + Catalog> Cloud for Held {}

#[derive(Debug)]
pub(crate) enum Account {
    Cloud(Arc<dyn Cloud>),
    Compute(Arc<dyn Compute>),
}

impl Account {
    pub(crate) fn stock(&self) -> &dyn Compute {
        match self {
            Self::Cloud(held) => &**held,
            Self::Compute(held) => &**held,
        }
    }

    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { self.stock().stock().machines }

    pub(crate) fn addresses(&self) -> Result<&dyn Supplier<Address>, AccountError> { self.storage() }

    pub(crate) fn storage<T: Stocked>(&self) -> Result<&dyn Supplier<T>, AccountError> {
        let held = self.stock();
        T::among(held.stock()).ok_or_else(|| AccountError::Unavailable { target: held.provider().to_string(), missing: T::NAME })
    }
}

pub(crate) trait Stocked: Resource {
    const NAME: &'static str;

    fn among(stock: Stock<'_>) -> Option<&dyn Supplier<Self>>;
}

macro_rules! stocked {
    ($($kind:ident in $field:ident),+) => {$(
        impl Stocked for $kind {
            const NAME: &'static str = concat!("independent ", stringify!($field));

            fn among(stock: Stock<'_>) -> Option<&dyn Supplier<Self>> { stock.$field }
        }
    )+};
}

stocked!(Disk in disks, Snapshot in snapshots, Image in images, Address in addresses);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    async fn at(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Account, AccountError> {
        let located = |region: Option<&str>, zone: Option<&str>| Location { region: region.map(str::to_owned), zone: zone.map(str::to_owned) };
        Ok(match place {
            Place::Aws { region, zone } => Account::Cloud(Arc::new(aws::Account::new(&self.aws(region, target).await?, located(Some(region), zone)))),
            Place::Azure { subscription, group, region, zone } => {
                let subscription = azure::Subscription { client: self.azure(target)?, id: subscription.to_owned(), group: group.map(str::to_owned), location: located(region, zone) };
                Account::Cloud(Arc::new(subscription))
            }
            Place::Digitalocean { region } => Account::Cloud(Arc::new(digitalocean::Team::new(self.digitalocean(target)?, region.map(str::to_owned)))),
            Place::Google { project, region, zone } => Account::Cloud(Arc::new(google::Project { client: self.google(target)?, id: project.to_owned(), location: located(region, zone) })),
            Place::Hostinger { data_center } => Account::Compute(Arc::new(hostinger::Account::new(self.hostinger(target)?, data_center))),
            Place::Incus { machine, pool } => Account::Compute(Arc::new(incus::Project::new(self.incus(machine)?, pool.map(str::to_owned)))),
        })
    }

    async fn cloud(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Arc<dyn Cloud>, AccountError> {
        match self.at(place, target).await? {
            Account::Cloud(held) => Ok(held),
            Account::Compute(held) => Err(AccountError::Unavailable { target: held.provider().to_string(), missing: "networks, DNS zones or managed databases" }),
        }
    }

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> { self.scope(capacity.credential_scope()).placed(capacity, id, None).await }

    pub(crate) async fn placed(&self, capacity: &Capacity, id: Option<&str>, placement: Option<DiskPlacement>) -> Result<Account, AccountError> {
        let place = Place::of_capacity(capacity, id).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "provider account" })?;
        self.at(place.within(placement.as_ref()), capacity).await
    }

    pub(crate) fn database_account(&self, target: impl fmt::Display, spec: &provider::digitalocean::Postgres) -> Result<digitalocean::Team, AccountError> {
        Ok(digitalocean::Team::new(self.scope(spec.credential.as_ref()).digitalocean(target)?, Some(spec.region.to_string())))
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let sold = match offering {
            HostedService::AwsRds(spec) => Some((Engine::Postgres, spec.class.as_ref(), None)),
            HostedService::AzurePostgres(spec) => Some((Engine::Postgres, spec.size.as_ref(), Some(spec.tier.as_ref()))),
            HostedService::GoogleCloudSql(spec) => Some((Engine::Postgres, spec.tier.as_ref(), None)),
            HostedService::DigitaloceanPostgres(spec) => Some((Engine::Postgres, spec.size.as_ref(), None)),
            HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} | HostedService::DopplerProject {} => None,
        };
        let Some(((engine, size, tier), place)) = sold.zip(Place::of_service(offering)) else { return Ok(None) };
        let catalog: Arc<dyn Catalog> = self.scope(offering.credential_scope()).cloud(place, offering).await?;
        Ok(Some(catalog.offer(&Terms { engine, size, tier, major, at }).await?))
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> {
        Ok(self.scope(provider.credential_scope()).cloud(provider.into(), target).await?)
    }

    pub(crate) async fn mesh_peers(&self, mesh: &network::Mesh) -> Result<Vec<Observation<Peer>>, AccountError> {
        let account = self.scope(mesh.credential_scope());
        let peers: Arc<dyn Supplier<Peer>> = match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, .. }) => Arc::new(netbird::Client::connect(endpoint.as_ref().clone(), account.token(NETBIRD, mesh)?)?),
            network::Mesh::Tailscale(network::Tailnet { tailnet, .. }) => Arc::new(account.tailscale(mesh)?.tailnet(tailnet)),
        };
        Ok(peers.discover().try_collect().await?)
    }

    fn tailscale(&self, mesh: &network::Mesh) -> Result<tailscale::Client, AccountError> {
        let oauth = || self.keys(TAILSCALE, mesh).map(|[id, secret]| tailscale::Credential::OauthClient { id, secret });
        let connect = || Ok(tailscale::Client::connect(self.token(TAILSCALE, mesh).map(tailscale::Credential::AccessToken).or_else(|_| oauth())?)?);
        self.clients.tailscale.get_or_try_init(connect).cloned()
    }

    // --- [ZONES]

    pub(crate) async fn zone_provider(&self, zone: &DnsZone) -> Result<Option<Arc<dyn ZoneProvider>>, AccountError> {
        let account = self.scope(zone.credential_scope());
        Ok(match (zone, Place::of_zone(zone)) {
            (DnsZone::Cloudflare(place), _) => Some(Arc::new(Zones { client: account.cloudflare(zone.id())?, account: place.at.account.as_ref().map(ToString::to_string) })),
            (_, Some(place)) => Some(account.cloud(place, zone.id()).await?),
            (_, None) => None,
        })
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let domain = zone.id().domain().as_ref();
        Ok(match self.zone_provider(zone).await? {
            Some(provider) => ZoneClient::open(provider, domain, zone.managed().and_then(|(origin, _)| origin.id())).await?,
            None => ZoneClient::external(domain).await?,
        })
    }

    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &provider::cloudflare::Tunnel) -> Result<(Tunnels, CacheRules), DeploymentError> {
        let bound = self.zone_client(zone).await?;
        let account = bound.zone().observed.account.as_deref().and_then(|account| account.parse().ok());
        let unavailable = || AccountError::Unavailable { target: zone.id().to_string(), missing: "Cloudflare account for its tunnel" };
        let (rules, account) = self.cache_rules(zone, bound.zone())?.zip(account).ok_or_else(unavailable)?;
        Ok((Tunnels::new(self.scope(tunnel.credential.as_ref()).cloudflare(zone.id())?, account), rules))
    }

    pub(crate) fn cache_rules(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<CacheRules>, AccountError> {
        let rules = || Ok(CacheRules::new(self.scope(zone.credential_scope()).cloudflare(zone.id())?, authority.identity.id.clone()));
        (authority.observed.provider == Some(Provider::Cloudflare)).then(rules).transpose()
    }
}
